# focus-model -- Focus Tool Provider

## Overview

`focus-model` is a tool provider ([rp.md § Plugin-Provided
Tools](rp.md#plugin-provided-tools)) that owns **knowing how to focus an
optical train**: it sizes a V-curve sweep from the train's optics and
the filter's wavelength, predicts where the sweep should start from
what it remembers of the train, tries a three-frame short focus there
first, walks the sweep through `rp`'s
primitive tools as an MCP client when the short focus does not hold,
gates and fits the samples, confirms
the vertex, retries when the minimum was not bracketed, puts the
focuser back when nothing worked, and records every run. Its memory —
each train's reference filter, per-filter offsets, temperature
coefficient, last good focus per filter and run history — lives in a
[redb](https://crates.io/crates/redb) store keyed by train. A night
document focuses a train with one `focus_train` call and a `train_id`,
and the offsets that call predicts with are what
`determine_filter_offsets` measured on an earlier night.

`rp` keeps the physics and the measurements: `move_focuser` with its
backlash compensation and settle rule, `capture` and `measure_stars`,
the train model with its optical facts, the guider handshake, and the
`focus_started` / `focus_complete` / `focus_failed` events it emits
around the provider's `focus_train` calls. The provider never moves
anything except through `rp`'s tools.

### Tenets

1. **Size the sweep from the telescope, not from a guess.** The critical
   focus zone of the optics at the filter's wavelength sets the step;
   the geometric growth of a defocused star sets the half width so the
   sweep ends at a known multiple of the focused HFR. A train whose
   optics are incomplete needs a configured sweep; there is no default
   grid.
2. **Start where the last sweep ended, corrected.** The predicted start
   is the most recent confirmed focus, moved by the filter offset and
   the temperature term the record can supply. Every term the record
   cannot supply is omitted and named. The prediction is an
   optimisation: focus is reached without it. A predicted start is
   measured before it is trusted: three frames there and either side
   of it place focus, a frame at the place they name confirms it, and
   anything short of that walks the full sweep
   ([The short focus](#the-short-focus)).
3. **Retry with the same parameters; shift, never widen.** A failed fit
   is repeated up to `max_attempts` times, the way N.I.N.A. and Ekos
   retry, the grid shifted toward focus whenever the samples say it
   lies past one end of them — a monotonic curve that lost no frames
   past the end its lowest sample sits nearer, or stars that ran out on
   one side only while the samples that kept them fall strictly toward
   the other ([The sweep](#the-sweep)). The shift centres the next grid
   on the vertex the fit extrapolated past that end, at most three half
   widths from the centre that failed, and moves it half a width when
   the fit placed no such vertex. No attempt halves or doubles the
   step.
4. **Put things back.** A sweep that fails after every attempt, a
   cancelled sweep and an equipment error all end with the focuser
   moved back to where it was before the call — the position read at
   the start, never the predicted one. Guiding paused for the sweep is
   resumed on every exit, and guiding stopped for a sweep through the
   guide camera is started again on every exit but a cancellation and
   a failed re-centre, which leave it stopped ([Guiding](#guiding)).
5. **Every run is recorded, the failed ones most of all.** A run carries
   its outcome, its prediction, its fit and every curve point as the
   sweep measured it — every attempt's, and the ones a device error or
   a cancellation stopped the walk after, each at the position the
   focuser reported reaching. A run begins where the sweep is planned:
   from there on a call that fails before its first frame is recorded
   too, with its samples null, while a refusal before that — an
   unknown train or filter, optics that cannot size a sweep, a focuser
   that cannot be read — is an error and nothing else, because there
   is no sweep to record. Only a confirmed run teaches the model where
   focus is; a failed run is the one an operator reads the morning
   after.
6. **Stale means unknown.** A record whose focuser, camera, filter
   set, optics or temperature sensor no longer match the train predicts
   nothing, is reported stale naming the field, and is replaced by the
   next write.
   A fact the train does not report is not a change. Age alone is not
   a criterion.
7. **No actuation at startup.** The provider answers `tools/list` with
   no `rp` in sight and connects to `rp` lazily, per tool call. Nothing
   moves until a client asks for focus.

## Architecture

`focus-model` is both an MCP **server** (`/mcp`, registered in `rp` as
a `type: "tool_provider"` plugin) and an MCP **client** of `rp` (the
standard `rp-mcp-client`). A
client of `rp` — a `session-runner` document, an operator's MCP client
— calls `focus_train` on `rp`; `rp` resolves the train named by the
argument, emits `focus_started`, proxies the call here; the tool body
connects back to `rp` and drives the focuser, the wheel, the camera and
the guider through `rp`'s primitives; the result goes back through `rp`
verbatim, with progress relayed and cancellation forwarded, and `rp`
emits `focus_complete` from it (or `focus_failed` from the error).

```
  session-runner / operator        rp (equipment gateway)              focus-model (tool provider)
  ┌───────────────────┐            ┌───────────────────────────┐        ┌────────────────────────────┐
  │ tools/call        ├───────────►│ focus_started             │        │ /mcp  focus_train          │
  │  focus_train      │            │ proxy: focus_train        ├───────►│  ├─ FocusStore (redb)      │
  │  {train_id,       │◄───────────┤ progress + result         │◄───────┤  ├─ sizing, prediction     │
  │   filter?,        │            │ focus_complete / _failed  │        │  └─ McpClient ─┐           │
  │   center?,        │            │                           │        └───────────────┼────────────┘
  │   lease_id?}      │            │                           │                        │
  └───────────────────┘            │                           │                        │
                                   │ get_train_info, get_refocus_plan, get_focuser_position, get_focuser_temperature,
                                   │ get_filter, set_filter, move_focuser, capture, measure_stars,
                                   │ get_guiding_stats, pause_guiding, resume_guiding,
                                   │ stop_guiding, acquire_train_lease, release_train_lease, center_on_target,
                                   │ start_guiding — every actuating call under the run's lease
                                   └───────────────────────────┘
```

Each tool call dials `rp` for itself, bounded by the ten seconds `rp`
bounds its own provider dial with and watching the caller's
cancellation: `focus_train` holds the provider's focus claim from its
first line, so an `rp` that accepts the connection and then says
nothing must not wedge the tool.

There is no cycle at startup: `rp` dials the provider once to discover
its tools, and the provider does not need `rp` to answer `tools/list`.
`rp`'s packaged unit orders itself `After=` this one so a cold boot
finds the provider up before `rp` dials it.

### Port

11173 (configurable). `/mcp` and `/health` share the `server` block —
the same `server.tls` and `server.auth` guard both, so `rp`'s
registration `auth` is the same observatory credential every other
first-party client presents.

### Transport

Stateless streamable HTTP with JSON responses (`legacy_session_mode =
false`, `json_response = true`), the stack `rp` itself serves. The
`Host` allowlist is rmcp's loopback defaults plus the machine's
hostname, the authority of `server.advertised_url` when it is set (its
port included when the URL names one), the explicit bind address, and
every non-loopback interface address on a wildcard bind — the same
derivation `rp` uses ([rp.md § MCP Server](rp.md#mcp-server)), so `rp`
can dial the provider by hostname, by LAN address or by the public name
an ACME install gives it, not only through `localhost`. A request
addressed to any other authority is answered `403 Forbidden`.

On an ACME install `rp` dials `https://focus-model.<domain>:11173/mcp`,
the name the wildcard certificate covers, and doctor writes that URL
into `server.advertised_url` ([doctor.md § ACME
convergence](doctor.md#acme-convergence)). Without it the provider
refuses `rp`'s requests, and `rp`, which dials every provider at
startup, does not start.

## Tools

`focus_train` and `determine_filter_offsets` are registered gated, a
provider tool's default in `rp`, and the other six ungated (`"gate":
"none"`). `rp`'s line is "moves the mount or exposes the optics": the
two that sweep re-centre the target with `center_on_target` after a
sweep through the guide camera ([Sweeps through the guide
camera](#sweeps-through-the-guide-camera)), which slews the mount, so
`rp` refuses them while conditions are unsafe and cancels one in
flight on the unsafe transition ([rp.md § In-Flight Tool
Calls](rp.md#in-flight-tool-calls)), and the other six move
nothing. The two that sweep take an optional `lease_id`, the caller's
train lease, and run every call under it; without one they take a
lease of their own ([The run's lease](#the-runs-lease)). `focus_train`
is declared in the registration's `focus_tools` map, so `rp` brackets every call with the focus event
triple ([rp.md § Tool Provider
Registration](rp.md#tool-provider-registration)).

`determine_filter_offsets` deliberately is not, though it drives the
same devices. `rp` builds `focus_complete` from the result's
top-level `position`, `hfr`, `best_position`, `best_hfr`, `confirmed`,
`fit_r_squared`, `samples_used` and `steps`, and a procedure that
walks every filter in every round has no single one of those. A triple
with every field null would be worse than no event: `rp`'s Guide Focus
Watch decides from that payload whether a `focus_complete` touched the
guiding train. Declaring the tool means first nominating one sweep as
the call's focus and carrying it at the top level — a change to the
focus-event contract, not something a procedure can improvise.
Undeclared, the rig is still observable: `rp` emits its own
`move_focuser_*` and
`capture_*` operation envelopes for every primitive the procedure
drives, and every sweep is a run `get_focus_runs` reads.

Every tool takes a `train_id`. The provider resolves the train through
`rp`'s `get_train_info` — the terminal camera, the terminal focuser,
the sole filter wheel with its names and wavelengths, and the `optics`
block — and never carries a per-train device list of its own. A train
without a terminal focuser or without a camera is a tool error naming
the train before anything moves.

### `focus_train {train_id, filter?, center?, lease_id?}`

Focuses a train: walks the train's refocus plan, and for each step
predicts the start, sizes and walks the sweep, confirms, records.

Every call reads `rp`'s `get_refocus_plan` for the train it is given
([rp.md § `get_refocus_plan` Contract](rp.md#get_refocus_plan-contract))
and walks it in order: each step is a full sweep of that step's
focuser through its run train's camera (`camera_id`), recorded on the
run train's record. The plan is a read: `rp` decides the order, the
provider executes it, and never calls its own tools through `rp` to do
so. What a call sweeps follows from the train's topology, so a client
asks for focus without knowing it:

- **An imaging train**'s plan is its own focuser, since an imaging
  train holds at most one ([rp.md § Optical
  Trains](rp.md#optical-trains)): one sweep through its camera.
- **A guiding train with a focuser of its own behind a focuser it
  shares with the imaging train** (`pier1`'s `[zwo-eaf, scops-oag,
  guide camera]`) gets its own focuser swept through the guide camera,
  and nothing else: the shared focuser is the imaging train's, and
  only the imaging train's runs move it. The sweep focuses the guide
  path for wherever the imaging train's last run left the shared
  focuser. When the imaging train refocuses, the guide focus moves
  with it, by what the imaging camera needs; `rp`'s Guide Focus Watch
  keeps its baseline across that run and judges the guide frames
  measured after it, so a guide path the run left soft is answered by
  another sweep of the guide focuser
  ([rp.md § Guide Focus Watch](rp.md#guide-focus-watch)).
- **A guiding train with no focuser of its own**, behind a focuser the
  imaging train holds, has no plan: `rp` refuses it, naming the
  imaging train, and the call fails with that refusal before anything
  moves. The imaging train's sweep is what focuses such a guide path.
- **A guiding train that shares nothing** (a separate guide scope with
  its own focuser) gets its own focuser swept through the guide camera.

`rp` plans one step for every train, so a walk is one sweep; the walk
below takes a plan of any length.

The whole walk runs under one train lease
([The run's lease](#the-runs-lease)): the caller's, when the call
carries `lease_id`, or one the provider takes for the walk's trains
and the mount. A step through the guide camera runs with guiding
stopped, and after the walk the provider re-centres the target and
starts guiding again, under the same lease
([Sweeps through the guide camera](#sweeps-through-the-guide-camera)).

Each step's sweep runs this body against the step's run train:

1. Resolves the train and its `optics`; reads the focuser's position
   (with its bounds), the train's temperature ([The temperature
   source](#the-temperature-source)) and the wheel's current filter
   when the train has a wheel. A temperature read that fails is no
   reading, not a failed call: it is a term of the prediction, and
   the sweep runs without it. A `temperature_sensor` on a train whose
   own focuser reports a temperature is refused here, naming both
   focusers. The sweep's filter is the call's `filter` when the run
   train has a wheel, else the current one, else null on a filterless
   train; which steps take the call's `filter` is below.
2. Loads the train's record and judges it against the live train
   ([Store](#store)). A stale record predicts nothing.
3. Sizes the sweep ([Sweep sizing](#sweep-sizing)) for the filter's
   wavelength and computes the [predicted start](#the-predicted-start).
4. Refuses, before anything moves, a focuser parked outside the
   travel `rp` reports: the sweep's grid would clamp into range and
   the put-back could not climb back out.
   On a step through the guide camera it then stops guiding, when the
   guider is not idle ([Sweeps through the guide
   camera](#sweeps-through-the-guide-camera)).
5. Pauses guide corrections when the step moves a focuser the guiding
   train shares and guiding is active ([Guiding](#guiding)) — before
   anything moves, so no correction chases the focuser. A guider that
   will not pause stops the call there, and the attempt is recorded
   like any other failed run.
6. Moves to the prediction when there is one worth moving to, and
   switches the wheel when the sweep's filter is other than the
   current one.
7. Tries the [short focus](#the-short-focus) when the record predicted
   a start, and runs the [sweep](#the-sweep) — attempts, gate, fit,
   confirmation — when it does not hold or there was no prediction.
8. Appends the run to the record and updates the filter's last good
   focus on a confirmed result.

After the last step the provider resumes guiding if the walk paused
it, or, if it stopped guiding, re-centres the target and starts guiding
again ([Guiding](#guiding)), releases the lease if it took one, and
answers.

Every run the history keeps leaves two lines at `info`, whatever ended
it: `focusing` as it starts — the train, the focuser, the filter, the
sweep's size and the predicted start — and `focus run ended` as it is
recorded — the outcome, the method, the short focus's `fallback`, the
position the run focused at and the HFR
there (null on a run that failed, whose focuser is put back: [Put-back
and cancellation](#put-back-and-cancellation)), the fit's vertex and
R², the attempts, the confirmation frame's
position, HFR, listed stars measured and verdict, and the error of a
run that has one. The record is the whole account ([Store](#store));
the two lines are what a log kept at `info` holds of every run, the
attempts that failed to fit and a rejected confirmation being logged
at `warn` ([The sweep](#the-sweep), steps 5 and 7).

All steps are checked before anything moves: the walk reads each run
train's `get_train_info` and refuses a plan with a step whose focuser
is not its run train's terminal focuser, since a sweep moves its
train's terminal focuser and is recorded on that train, so it cannot
measure that step. No config `rp` loads plans such a step, since an
imaging train holds at most one focuser and only the guiding train's
own terminal focuser runs in the guiding train; the check keeps the
walk from moving a focuser it cannot measure should a plan hold one.
A failed step stops the walk and puts back only that step's focuser;
completed steps are good positions.

A `filter` is passed to each step whose
run train has a wheel and checked against that wheel before anything
moves; a step through a train without a wheel sweeps with nothing in
the path. A `filter` on a call none of whose steps runs through a
wheel is an error.

One focus run at a time: a second `focus_train` while one is in
flight is refused rather than queued, because the two would move the
same focuser, measure each other's frames and put each other back.
`reset_focus_model` and `set_focus_offsets` take the same claim: one
throws measurements away, and the other writes by hand the two fields
`determine_filter_offsets` writes at the end of a procedure that can
run for half an hour — a hand-entered write landing mid-procedure
would be replaced, or dropped as a reference the procedure had not
measured against. The reads answer throughout. The claim
covers this provider's calls and nothing more. The interlock across
clients is `rp`'s to own, not something a provider can enforce: the
run's train lease, under which `rp` refuses every other caller's
`move_focuser`, `set_filter` and `capture` on the run's trains ([The
run's lease](#the-runs-lease)).

The provider's call is one `focus_*` triple — `rp`'s bracket around
the outer call. The result is that of one step, with `steps` beside it
listing every sweep, which the bracket carries onto `focus_complete`.

Result:

```jsonc
{
  "train_id": "imaging",
  "filter": "Ha",
  "prediction": {
    "from_position": 29740,
    "start": 29812,                        // null when there is no prediction
    "terms": { "last_good": 29766, "offset": 46, "temperature": 0.0 },
    "missing": ["temperature_coefficient"],  // the terms the record could not supply
    "moved": true,
    "skipped": null                        // why a prediction was not moved to
  },
  "sweep": { "step_size": 27, "half_width": 108, "points": 9,
             "source": "derived", "predicted_slope": 3.7 },
  "method": "sweep",                       // "short" when the short focus held
  "short": { "centre": 29812, "wing": 65, "points": [ /* the three frames */ ],
             "vertex": 29771.4, "slope": 4.4, "focused_hfr": 1.0,
             "confirmation": null,
             "fallback": "outside",         // null when it held; null `short` when none was tried
             "grid_centre": 29771 },        // null unless `outside` moved the grid
  "position": 29771, "hfr": 1.04,
  "best_position": 29769, "best_hfr": 1.02,
  "confirmed": true, "fit_r_squared": 0.97, "samples_used": 8,
  "attempts": 1, "wing_slope": 3.9,
  "attempts_log": [],                      // one entry per attempt that failed before this one
  "reference": { "position": 29812, "document_id": "…", "listed": 236 },
  "confirmation": { "position": 29771, "document_id": "…", "hfr": 1.04, "star_count": 231,
                    "accepted": true,
                    "rejected": null },     // "starless", "sparse" or "worse" when not accepted
  "curve_points": [ { "position": 29663, "hfr": 4.1, "star_count": 240,
                      "document_id": "…", "rejected": null } ],
  "temperature_c": 12.4,
  "guiding_paused": false,
  "guiding_stopped": false,                // true when the call stopped guiding and started it again
  "recentred": null,                       // center_on_target's result when the call re-centred
  "recorded": { "last_good_updated": true, "runs": 12 },  // "error" names a write that failed
  "model": "fresh",
  "steps": [ { "focuser_id": "main-focuser", "run_train_id": "imaging",
               "camera_id": "main-cam", "position": 29771, "hfr": 1.04,
               "best_position": 29769, "best_hfr": 1.02, "confirmed": true,
               "samples_used": 8 } ]
}
```

`method` is `short` when the [short focus](#the-short-focus) held and
`sweep` otherwise, and `short` is its account: null when none was
tried (no prediction, or `determine_filter_offsets`), and otherwise its
`centre`, its `wing` distance, its `points` (the reference frame's
own, then the wings it took, each `{position, hfr, star_count,
document_id, rejected}`; the reference frame's alone when it gave way
before a wing), the parabola's `vertex` (unrounded), `slope` (pixels per
100 steps) and `focused_hfr` (null when no parabola that opens upward
was fitted), the `confirmation` frame it took, `fallback`, why the
run walked the grid instead: null when it held, and when a failure ended
the run before its verdict (`outcome` `cancelled` or `error`), and
`grid_centre`, where the grid that followed an `outside` fallback
centred, null when it centred on `centre` ([The short
focus](#the-short-focus)).

`position` and `hfr` are where the focuser was left and what was
measured there — the vertex when the confirmation was accepted, the
lowest accepted sample otherwise (`confirmed: false`); `best_position`
and `best_hfr` keep their fitted meaning. `sweep.source` is `derived`,
`configured` (both `step_size` and `half_width` from the train's config
block) or `mixed`. `model` is `fresh`, `empty` (no record before this
run), `stale: camera_id changed from a to b` (a stale record that
predicted nothing), `reset: camera_id changed from a to b` (this run
replaced it) or `unrecorded` — the sweep found focus and the store
would not take the run, which is reported in `recorded.error` rather
than raised as a failure, because the focuser is at focus and a
document that retried it would sweep a train that is already there.
`reference` is the reference frame of the attempt that produced the
result — where it was taken and how many stars it listed for the
sweep to measure ([The sweep](#the-sweep), step 2); `star_count` in
`confirmation` and `curve_points` counts those listed stars measured.
`confirmation` is the frame taken at the vertex and its verdict ([The
sweep](#the-sweep), step 5), `position` being where it was taken: the
vertex, unless the focuser settled short of it.
`attempts_log` is the account of the attempts that failed before the
one that produced the result ([The sweep](#the-sweep), the attempts
log), empty when the first fit held; `curve_points` carries every
attempt's samples, and each entry's `points` says how many of them are
its own.

`steps` lists every completed sweep of the walk in run order, one
`{focuser_id, run_train_id, camera_id, position, hfr, best_position,
best_hfr, confirmed, samples_used}` each. Every other field is that of
one step: the walk's step run in an imaging train when it has one —
the sweep through the imaging camera, which is what an imaging train's
own refocus rules compare against — and otherwise its only step.
`train_id` is the train the call named. `guiding_stopped` and
`recentred` say what the call did to guiding and to the pointing
([Guiding](#guiding)). `rp` reads the seven event fields off the top
level.

Progress: one `notifications/progress` tick per measured position —
a position is `frames_per_step` frames, one by default — and one for
the reference frame, `progress` counting them, `total` the positions
this sweep will walk (the grid after the focuser's bounds have clamped
it) plus the reference frame and the confirmation frame, message
naming the position and the measured HFR, or for the reference frame
the stars it listed.
A retry pushes `progress` past `total`, which is what a caller sees
when a sweep is repeated. A step that tries the
[short focus](#the-short-focus) totals its four frames — the reference
frame, the two wings and the confirmation — and a short focus that does
not hold pushes `progress` past that total as its grid is walked, the
way a retry does. A walk of several steps counts on across
them: `progress` never restarts, and each step's first tick raises
`total` by that step's positions, reference and confirmation.

### `determine_filter_offsets {train_id, filters?, reference?, rounds?, center?, lease_id?}`

Measures what the prediction's `offset` term is made of: how far each
filter focuses from a reference filter, as the median of repeated
differences.

1. Resolves the train and its wheel. A train without a filter wheel is
   an error — an offset is a difference between filters, and a train
   without a wheel has none. `filters` defaults to the wheel's names,
   `reference` to the record's reference filter when the list holds it
   and otherwise the first of the list, and `rounds` to 2, at most 5. Every name must be on the
   wheel, the reference must be one of `filters`, and a `filters` list
   holding nothing but the reference is an error naming the train:
   there is nothing to measure against it. The sweep is sized for
   every filter here too, before the first one moves: optics it cannot
   be derived from is a configuration fault identical for every
   filter, and meeting it once per filter would report a procedure
   that measured nothing instead of the sizing error that explains
   it. A focuser parked outside its configured travel is refused the
   same way and for the same reason: it is a fact about the rig, not
   about a filter, and so is a grid wider than the cap a sweep may
   walk, which needs no centre to know. What the focuser's bounds
   leave of a grid does need one, and stays the round's to find.
2. Sweeps, per round, the reference first and then each other filter,
   and after the last round the reference once more — the closing
   sweep, numbered with the last round — so that every other filter's
   sweep lies between two reference sweeps.
   Every sweep is the body `focus_train` runs — prediction, sizing,
   walk, gate, fit, confirmation, and the put-back a sweep that failed
   or was cancelled makes — and is recorded on the train's record as a
   run like any other, updating that filter's last good focus when it
   confirms. It never tries the [short focus](#the-short-focus): an
   offset is the difference of two vertices measured minutes apart,
   and a short focus's lean of a few steps toward where it started
   would enter it whole. A sweep that confirmed leaves the focuser at the focus it
   found, as `focus_train` does; the procedure puts the rig back once,
   at the end, not between filters. The sweeps are the provider's own, not
   `focus_train` calls through `rp`: the procedure holds the
   one-run-at-a-time claim for its whole length, so reaching its own
   tool through `rp` would leave it waiting on a claim it is holding
   itself. The procedure sweeps the train's own terminal focuser
   through the train's camera; it walks no refocus plan. On a guiding
   train every sweep is a sweep through the guide camera: the procedure
   stops guiding once, before its first sweep, keeps it stopped across
   every sweep, and re-centres the target and starts guiding again at
   the end ([Sweeps through the guide
   camera](#sweeps-through-the-guide-camera)). The whole procedure, its
   final put-back, re-centre and start included, runs under one lease
   ([The run's lease](#the-runs-lease)), so no other workflow can take
   the train, the mount or the guider between two of its sweeps.
3. Differences: each confirmed sweep of a filter contributes its
   position minus where the reference stood at the moment it was
   measured. That is the reference interpolated linearly in time
   between the confirmed reference sweeps on either side of the
   filter's sweep — its own round's and the next round's, or the
   closing sweep in the last round — and rounded to whole steps, half
   a step away from zero. A sweep is placed in time when it answers,
   which is when its confirmation frame was taken. A reference sweep
   that did not confirm is passed over, and the bracket reaches to the
   nearest confirmed reference sweep on that side instead. A filter
   sweep with no confirmed reference sweep on one side of it
   contributes nothing, because one reference position cannot tell
   drift from offset, and neither does a filter sweep that did not
   confirm. A bracket whose two sweeps answered at the same moment has
   no time to place the sweep in, and takes the midpoint of its two
   positions. The procedure carries
   on past a sweep's own verdict on its filter — a fit that did not
   hold, or a grid that cannot be walked around where that filter's
   sweep would centre — and stops for everything else: a device that
   failed, a store that could not be read, a caller that cancelled.
   That is the difference between a measurement that did not work and
   a rig or a record that cannot be used. The train is read again
   after every sweep: it is `rp`'s configuration, and an operator can
   edit it while half an hour of sweeps runs. A camera, focuser,
   wheel or filter set that is not the one the call resolved ends the
   procedure,
   the sweep that was running included — the offsets are differences
   measured through one rig, the record is written under the identity
   the call started with, and the put-back drives the devices it
   found. What the check cannot do is make the write atomic with the
   read: `rp` versions nothing a provider could pass back with its
   own write, so a train edited in the moment between the last sweep's
   read and the store write is not caught. That window is the write
   itself against the minutes a sweep takes, and a record whose
   devices no longer match is reported stale and replaced rather than
   trusted (tenet 6), which is the standing answer to a rig that
   changed. It drives those and no others: a device that replaced one
   of them is left where its own sweep left it — at the focus that
   sweep measured, or back at the position it found, which is
   `focus_train`'s own put-back on its own focuser. This call read no
   starting position for it, and moving it to one measured through
   another rig would be a restore in name only. A put-back that names
   a device `rp` no longer has fails and is reported in
   `restored.error`, which is the truthful answer: what the call
   found is not there to be put back.
4. Each filter's offset is the median of its differences, and the
   reference's is 0. An even number of differences takes the mean of
   the middle two, rounded away from zero, because an offset is whole
   steps. A filter with no usable round keeps no offset and is named in
   the result with why. When no filter has one, the call is an error:
   the procedure measured nothing to write, and the sweeps it recorded
   are what the morning after reads.
5. Writes the reference and the offsets, unless the caller has gone
   away: a cancellation is checked once more before the write, since
   the sweeps notice one between their own primitive calls and the
   last of them has no call left to notice it in. A cancelled
   procedure writes no offsets and measures nothing away — every
   sweep recorded its own run as it went, which is what the morning
   after reads. Offsets this call did not
   measure are left alone — whether the call never asked for that
   filter or asked and could not place it — because they are
   differences against the same reference and nothing measured here
   contradicts them: a night of cloud does not unmeasure an earlier
   one. A call that changes the reference drops them instead, since
   they are differences against a filter that no longer is one, and
   names them in `recorded.offsets_dropped`. The result's `offsets`
   is the record as it stands after the write, so the two agree —
   and when the store refused the write, `recorded.offsets_written`
   is false, `recorded.error` names the refusal and `offsets` is what
   the call measured rather than what the record holds.
   `unmeasured` names what *this call* could not place whether or not
   an older offset for it survives.
6. Restores the filter that was selected before the call and moves the
   focuser to that filter's measured position from the last sweep that
   measured it — the confirmed focus, or the lowest sample the sweep
   accepted when the confirmation was rejected. Either is a place a
   frame was taken, which is what the restore is for; the differences
   an offset is made of are a stricter question and take confirmed
   positions only. A sweep the procedure refused — the one the train
   changed under — is not among them either: what it measured is a
   position on a rig this call did not start on, and the focuser goes
   back to where the call found it instead. Its run is in the history
   all the same, written by the sweep itself. A
   pre-call filter this call never measured leaves the focuser where
   the call found it, and a wheel that will not turn back is read
   rather than asserted, so the position is only ever reported beside
   the filter it was measured through. A wheel that named no filter
   when the call started has nothing to put back in the path — the
   rounds have selected one since — and is reported that way rather
   than as a restore. When the wheel is left holding
   a filter this call measured nothing through, the focuser stays
   where the last sweep put it: the position the call started at was
   measured through another filter, and moving to it would be a
   restore in name only. The move is proved, not
   assumed: `move_focuser` answers a deadline that expired over an
   idle device with the position it actually reached, so a short
   landing is tried once more and then named. The restore runs on the client a cancellation
   cannot reach. On a call that answers, a rig that will not go back is
   reported in `restored.error` rather than raised: the offsets are
   measured and the write has been attempted by then — with
   `recorded.offsets_written` saying whether the store took them — and
   the focuser is at a filter's focus rather than mid-grid. On a call that fails, it is named beside the
   failure, as a failed put-back is for a single sweep.
   `restored.position` is a settled position or null: a move that
   errored may still be travelling — `rp` answers a move it gave up on
   at once, while the focuser it halted may still be coming to rest —
   so what was read back after
   one goes in the note rather than in a field that means where the
   focuser was left, and so does the reading taken where nothing was
   moved at all — a sweep `rp` abandoned mid-travel can still be
   going, so nothing there proves the focuser idle either. Both of
   those cases wait, up to ten seconds, for two readings to agree
   before the call answers: the one-focus-run claim is released when
   the body ends, and the next call must not read a position
   mid-flight and sweep from it. Two agreeing readings is
   the only idleness there is to see — `rp` reports where a focuser
   is, not whether it is moving — and stopping the travel is `rp`'s:
   a `move_focuser` that is cancelled or runs past its deadline halts
   the focuser and keeps its slot until the focuser reads idle ([rp.md § Focuser Tool
   Details](rp.md#focuser-tool-details)). A procedure whose sweeps left guiding
   paused tries that resume once more on its way out. Every sweep
   resumes what it paused, on its put-back or after the focus it
   found, and a sweep says when neither could: the pause is then the
   procedure's to undo, and this is its last chance. It is what the
   sweeps report, not what their errors read like, so a call that
   ended some other way never pulses a guider it did not pause.
   On a guiding train whose guider the procedure stopped, it then
   re-centres the target, when the call carries `center`, and starts
   guiding again, after the restore, on a procedure that measured and
   on one that failed, under the rules of a `focus_train` call
   ([Guiding](#guiding)): a cancelled procedure does neither, and a
   re-centre or start that fails is an error on the call, the
   offsets written before it surfaces.

The reference brackets every other sweep because focus drifts while
the wheel turns, and not only by what the temperature coefficient
predicts. Early one night on a refractor, the reference's focus fell
about a step a minute, 2.4–3.7 times what its probe's temperature and
the coefficient accounted for
([docs/validation/2026-11-13-focus-model-rig2-windows-offsets/](../validation/2026-11-13-focus-model-rig2-windows-offsets/README.md)).
A difference against the round's opening reference alone carries the
drift since that sweep, the filters swept late in the round the most
of it — about 13 steps there, against a critical focus zone of 29–39
— and every round has the same timing, so the rounds agree with each
other and their spread does not show it. The interpolation removes the
drift that is linear across a bracket; what still reaches an offset is
the drift's departure from a straight line over a round's length. The
closing sweep costs one sweep per call and gives the last round the
bracket the others get from the round after. Walking alternate rounds
in reverse order would spread the drift evenly over the filters but
leave all of them biased against the reference, which still comes
first; refocusing the reference at both ends of every round would
double its sweeps to measure what the next round's opening sweep
already measures.

A sweep is placed in time at its end, not its start: the end stands at
the same distance from the samples its focus was fitted to whether the
first attempt held or a retry did, and however long the wheel took to
turn before it.

On an imaging train, guiding is paused per sweep rather than held
paused across the procedure. Ten sweeps across a wheel is half an
hour, and leaving a mount uncorrected that long to save nine
handshakes is the wrong trade; a `focus_train` walk holds one pause
because its steps are minutes apart, not tens of minutes. On a guiding
train there is no such choice: the guide camera is the sweeps'
camera, so guiding is off for the whole procedure, and the operator
who runs it mid-night chooses that.

One focus run at a time: the procedure takes the claim `focus_train`
takes, and holds it until it has put the rig back.

Result:

```jsonc
{
  "train_id": "imaging",
  "reference": "Luminance",
  "rounds": 2,
  "offsets": { "Luminance": 0, "Ha": 46, "Red": -12 },
  "differences": { "Ha": [45, 47], "Red": [-12] },   // what each median was taken over
  "drift": { "Ha": [-3, -4], "Red": [-6] },          // the reference's move each difference was corrected by
  "unmeasured": [ { "filter": "OIII",
                    "why": "no sweep of 'OIII' confirmed between two confirmed reference sweeps" } ],
  "sweeps": [
    { "round": 1, "filter": "Luminance", "confirmed": true,
      "position": 29766, "hfr": 1.02, "error": null,
      "elapsed_s": 131.4 },                              // "not_recorded" names a sweep
                                                         // the store would not take
    { "round": 1, "filter": "OIII", "confirmed": false,
      "position": null, "hfr": null,
      "error": "not enough stars: 2 of 9 samples passed the gate; attempts: 1; …",
      "elapsed_s": 402.9 }
  ],
  "restored": { "filter": "Ha", "position": 29811 },
  "recorded": { "offsets_written": true, "runs": 18 },  // "error" names a write that failed
                                                        // and nulls "runs"; "offsets_dropped"
                                                        // names what a changed reference
                                                        // invalidated
  "model": "fresh",
  "guiding_stopped": false,                // true when the procedure stopped guiding and started it again
  "recentred": null                        // center_on_target's result when it re-centred
}
```

`sweeps` is every sweep the procedure ran, in the order it ran them,
each with where it left the focuser and what it measured there, or the
error that ended it and nulls. A sweep that focused and could not be
written carries `not_recorded`: the difference it measured still
stands, and the history is what is missing. A sweep that *failed* and
could not be written says so in `error`, after the failure itself. The run the record holds for the same
sweep carries the outcome in full (`confirmed`, `fallback`,
`not_enough_stars`, `monotonic_curve`, `poor_fit` or `error`) with its curve
points; `get_focus_runs` is where a sweep is read in detail.
`elapsed_s` is the seconds from the start of the rounds to the moment
the sweep answered, to a tenth: the time the interpolation places it
at, so every difference can be worked again from the result. The
closing sweep is the last entry, carrying the last round's number.
`differences` is what each median was taken over, so an operator can
see a spread the median hid. `drift` holds, beside each difference, how
far the interpolated reference had moved from the confirmed reference
sweep before that filter's sweep, in whole steps: the difference plus
its drift is the filter's position minus that earlier reference
position, which is what the difference would have been with no
correction. A night whose focus walks shows it here. `restored` is
where the call left the rig. `model` is as `focus_train` reports it for the call's first
sweep: `empty` when the train had no record before the call, `reset:
…` when that sweep replaced a stale one, otherwise how the record reads
once the offsets are written.

Progress: one tick per sweep, `total` the sweeps the procedure will run
(`rounds` × `filters`, and the closing sweep), message naming the
round, the filter and what the sweep measured, and marking the closing
sweep as such.

### `calibrate_temperature {train_id, since?}`

Fits the train's temperature coefficient from what it has already
measured: how far the focuser moves per degree, which is the term the
predicted start corrects a remembered focus with. It moves nothing,
takes no frame, and reaches `rp` only to resolve the train.

The fit is a least-squares line through the record's own runs. A run
is a candidate when it confirmed — a sweep or a
[short focus](#the-short-focus) — carries a position and carries a
temperature reading; the coefficient is the slope of position against
temperature, and `residual_steps` is the root mean square of the runs
about the fitted line — the night-to-night scatter, in focuser steps.
When both kinds of run are fitted, each lies about a line of its own
with the one slope, and the residual is taken about its kind's line
(below).

`since`, an RFC 3339 timestamp with its offset
(`2026-11-30T00:00:00Z`), makes only the runs recorded at or after it
candidates. It is the cut-off for a mechanical change to the train — a
focuser re-seated, a spacer added, a camera re-mounted — that moved
focus at the same temperature: a line through runs from both sides
of the change reads its step as temperature and tilts with it. The
runs before the cut-off stay
in the record; the fit only leaves them out, and a run whose time
does not read as a timestamp is left out with them, because nothing
places it after the cut-off. Without `since` every run the record
holds is judged, and no run's time is read. A `since` that does not
parse as an RFC 3339 timestamp — a date alone, or a time without its
offset, names no instant — is refused before anything is read.

Filters are put on one scale first. A run's position counts as its
measured position less its filter's offset, because two filters focus
in different places and a fit that mixed them would read that
difference as temperature. When every candidate run is on one filter
the offset is left out altogether: a constant shifts the line without
tilting it, so a train whose offsets were never measured still has a
coefficient. Otherwise a run whose filter the record holds no offset
for cannot be placed against the others, and is dropped and counted in
`unused`.

A run the wheel named no filter for is dropped before any of that,
because on a train with a wheel that means an unknown filter rather
than none, and two unknowns are not one scale. On a train without a
wheel every run is that way and they all share the one scale there
is, so the record's own wheel decides.

Whether the runs mix filters is asked again once the unplaceable ones
are gone. Three Luminance runs beside one unmeasured OIII run leave a
single-filter fit, and that fit rests on no offset at all, so no
later offset write can move it.

Result: `train_id`, `coefficient_steps_per_c`, `runs` (how many the
fit used), `short_runs` (how many of those were short focuses),
`span_c` (the temperature range they cover, within one kind of run
when both are fitted: below), `residual_steps`, `short_offset_steps`
(how far the short runs sit from the sweeps' line, in steps; null
unless both kinds were fitted), `filters` (the names those runs were
taken through), `offsets_used` (what the fit subtracted, empty when it
needed nothing), `since` (the cut-off in UTC, null without one) and
`unused` (`{why, runs}`, one entry per reason, for the recorded runs
the fit left out — `ran before 2026-11-30T00:00:00Z` and `recorded no
readable time` among them when a cut-off was named).

The fit takes the confirmed [short focuses](#the-short-focus) beside
the sweeps. A short focus holds only when its vertex lies within
`d / 2` of where it started, and there it leans toward its start by
nothing a fit can see. It reads a constant few steps from the sweeps
either side: on `rig2`, the short focuses that started within
0.35 `d` of focus read 1.9 steps below them, whichever side focus lay
on. A lean of several steps appears only from starts further out, which
the gate sends to the sweep
(https://github.com/rusty-photon/rusty-photon/issues/2060#issuecomment-8161966985).
A constant tilts no line through one kind of run, but it tilts a line
through both whenever the two kinds sit at different temperatures, as
they do in a record whose sweeps come from warmer nights than its
short runs. So with both present the short runs get an
intercept of their own: the coefficient is the slope the two kinds
share, each about its own line, and `short_offset_steps` is the
distance between the two lines. Each kind's slope stands on the
temperatures within it, so `span_c` is the wider of the ranges the
sweeps and the short runs each cover, and that is the span
`min_calibration_span_c` is held against. Two kinds that each span a
degree, ten degrees apart, carry a degree of slope between them, not
ten. A kind whose runs all sit at one temperature, such as a lone
sweep among short runs, carries no slope of its own: beside the other
kind it is left out, counted in `unused` as `came from the sweeps,
which span no temperature` or `came from the short focuses, which span
no temperature`, so it pads neither the run count the threshold is
held against nor the residual it would fit exactly. The write is the
coefficient with its run count, span, offsets and cut-off, onto the
record as it stands at write time; nothing else in the record is
touched. A fit without `since` writes no cut-off, so the record says
whether its coefficient was fitted over the whole record or from a
date on.

The coefficient stands on the offsets it was fitted with, so a later
write that moves one of them drops it rather than leave a number
describing a scale the record no longer keeps. A fit that subtracted
nothing — every run through one filter, or a train with no wheel — is
unaffected by any offset.

It refuses rather than write a coefficient nothing supports: fewer
candidate runs than `min_calibration_runs` (default 5), a span below
`min_calibration_span_c` (default 3.0 °C), a stale record — no run
measured through another camera or focuser describes this one — and a
train with no record at all. Each refusal names its threshold and what
the record does hold, and writes nothing.

The span is measured to a thousandth of a degree, and it is that span
the threshold is held against, the result reports and the record
keeps. A probe's reading is a short decimal — tenths of a degree, or
an `f32` widened to `f64`, as the ZWO EAF's is — which binary floating
point carries inexactly, so the difference of two readings carries a
residue: 5.1 − 2.1 computes as 2.9999999999999996, and an EAF's
8.03 − 5.03 as 2.999999523162842. To the thousandth, readings that
span 3 °C in their own decimals span 3 °C and meet a 3 °C threshold.
Readings less than half a thousandth apart span 0 °C, which every
threshold refuses.

Like the other writers it takes the provider's focus claim: a sweep in
flight is about to append the run the fit would want, and
`determine_filter_offsets` is about to write the very offsets that put
the filters on one scale.

### `get_sweep_plan {train_id, filter?}`

The sweep `focus_train` would run, without running it: `step_size`,
`half_width`, `points` (what the grid holds at that step, which the
critical focus zone's floor can make fewer than `sweep.points` asked
for), `end_ratio`, `source`, `optics` (the facts
used), `wavelength_nm`, `cfz_steps`, `hfr_focus`, `predicted_slope`
and `measured_slope` (the `wing_slope` of the filter's most recent run
that has one, a sweep's, or null), both in pixels per 100 steps, and `configured` (the train's
override block, or null). With no `filter` argument it previews the
filter in the path, as `focus_train` would, and reports it, which
means reading the wheel. A wheel that cannot be read — powered off,
disconnected — refuses the preview, naming the train and the wheel,
keeping the wheel's own error, and pointing at the argument: a named
`filter` is planned from configuration and the record without reading
the wheel, so it answers with the wheel unpowered. The preview does not
fall back to the reference filter instead, because that would size a
sweep for a filter that may not be in the path, and nothing in the
result would say so. Writes nothing, moves nothing. Errors: incomplete
optics with no configured sweep, naming the missing fact; a `filter`
not on the wheel; with no `filter`, a wheel that cannot be read.

### `get_focus_model {train_id}`

The model, judged against the live train: `model` (`fresh`, `stale:
…` or `empty`), `stale` (every changed field), the identity
(`focuser_id`, `camera_id`, `filters`, `optics`,
`temperature_sensor`), `reference_filter`,
`offsets`, `temperature_coefficient` with `coefficient_runs`,
`coefficient_span_c`, `coefficient_offsets` and `coefficient_since`,
`last_good` (one entry
per filter), the run
count as `runs_recorded`, and `last_run` — never the history. The
last run comes without its samples: every field of a run except
`curve_points`, plus `curve_points_recorded`, the count. The samples
are `get_focus_runs`, so a routine model read stays small. An unknown
train is `rp`'s own error, relayed.

### `get_focus_runs {train_id, limit?, filter?}`

The run history, newest first, each run with its curve points:
`runs`, `total` (before `limit`), `limit` default 20, at least 1.
`filter` restricts the list to one filter's runs, and takes a name the
record knows even when the wheel no longer holds it — reading last
season's Ha runs after a filter swap is what the tool is for. A name
neither the wheel nor the record knows is the usual error.

### `set_focus_offsets {train_id, reference, offsets}`

Writes the reference filter and the offsets by hand: every name must
be on the wheel, `offsets` maps filter name to integer steps relative
to the reference, and the reference maps to 0 (given or not). A train
without a wheel is an error. A stale record is replaced. A temperature
coefficient fitted with offsets these move goes with them; the runs
stay, so `calibrate_temperature` puts it back in one call. Refused while
a focus run or an offsets procedure holds the claim, both writing the
same fields. On a train that names a `temperature_sensor`, the probes
are read first and a sensor a sweep would refuse is refused here too
([The temperature source](#the-temperature-source)). Returns the model
as `get_focus_model` would.

### `reset_focus_model {train_id}`

Forgets what a re-homed or re-seated focuser invalidated: the runs,
`last_good` and the coefficient go; the reference and the offsets stay,
being differences between filters. The record also takes on the train
as it stands, which is the point of the tool after a swap the record
cannot see; `adopted` names every identity field it took over, so an
operator reading the result sees that the offsets it kept were
measured on the old one. Naming a `temperature_sensor`, changing it
or removing it is such a change: the reset takes the new sensor on and
keeps the offsets, which no temperature entered. It first reads the
probes as a sweep does, and refuses a sensor a sweep would refuse, so
a record never reads fresh under a sensor every sweep refuses. Returns `dropped`,
`kept`, `adopted` and the model. A train with no record is an error
naming it, and so is a
reset while a focus run is in flight: the sweep would append its run
to the record the reset had just emptied.

### The run's lease

Every run, on any train, runs under one `rp` train lease
([ADR-030](../decisions/030-a-train-lease-is-a-workflow-s-claim-on-its-trains.md)): a workflow's claim on
its trains, which holds their devices, and the mount when it claims
it, against every other caller. An actuating call on a held device
without the lease is refused at once, naming the lease's handle, so
nothing another workflow does lands between two of the run's calls.

- **The caller's lease.** A call that carries `lease_id` runs under
  it: every `capture`, `move_focuser` and `set_filter` of the run,
  the put-back's included, the `resume_guiding`, `center_on_target`
  and `start_guiding` around it, all carry the id. The caller holds
  the lease's trains and the mount; a night document passes its
  night's lease ([session-runner.md](session-runner.md)), so a
  refocus runs inside the night's claim.
- **A lease of its own.** A call without `lease_id` takes one lease
  before anything moves: `acquire_train_lease {lease_id, train_ids,
  claim_mount: true, holder: "focus-model"}`, `train_ids` naming at
  once every run train of the walk, or the procedure's one train, and
  besides them `rp`'s guiding train whenever the run may pause or stop
  guiding (`guide_coupled`, or a step through the guide camera), since
  its `resume_guiding` and `start_guiding` need a lease that holds the
  guiding train, and the train `center` names. A
  focus run claims the mount: it re-centres the target, and its
  sweeps must not have the field slewed away under them. The id is
  fresh each time, `focus-model-` and 32 hex digits, and the lease
  takes `rp`'s default idle window: a call in flight keeps a lease
  alive, and the walk's gaps between calls are seconds. `rp` grants
  the lease whole or refuses it at once when another workflow's lease
  holds a device of those trains or the mount, and the call fails
  with `rp`'s refusal, naming that lease's holder, before anything
  moves. The acquire follows the reads and the refusals that need no
  device, so a call refused for a bad argument takes no lease.
- **The release.** A lease of its own is released when the run has
  ended: after the put-back, the resume, the re-centre and the start,
  on every path — a run that focused, one that failed, one that was
  cancelled, and an acquire that was refused or cancelled, so that a
  lease `rp` granted after the caller stopped waiting goes too. The
  release runs on the client a cancellation cannot reach. One that
  fails is logged, not raised, because the lease ends on its own one
  idle window after its last call. A caller's lease is the caller's
  to release.
- **A lease that ends mid-run.** A release by its holder, an
  operator's force release, the idle window, `rp`'s unsafe transition
  or `rp`'s restart ends a lease, and the run's next call is refused
  with `rp`'s `lease '<id>' is not held: <why>`. The run stops there,
  puts back what it can and answers with that refusal. An ended lease
  holds nothing, so the put-back is sent again without the id and
  runs while no other workflow has taken the train; a put-back that
  another workflow's lease refuses is named in the error with the
  lease that holds the focuser. After an operator's force release, the
  why `released` by a handle, the run puts nothing back: the operator
  holds the devices now. The provider never takes again a
  lease that ended: under its caller's lease the caller decides what
  runs next, and its own lease ends at the unsafe transition together
  with the call, since both sweeping tools are gated and the
  transition cancels them ([Guiding](#guiding)).

### Sweeps through the guide camera

A **sweep through the guide camera** is a `focus_train` step whose run
train is the guiding train, or a sweep of `determine_filter_offsets`
addressed to the guiding train. It captures through the guide camera
under the run's lease, which also carries the guiding of the train
and holds it against every other caller: a `start_guiding`, a
`dither` or a slew from elsewhere is refused while the run holds the
guiding train and the mount. `rp` reads the guider's state before no
capture, and keeping `rp`'s captures and the guider's run apart is the
lease holder's job ([rp.md § The guide camera and the guider's run](rp.md#the-guide-camera-and-the-guiders-run)). Alpaca gives a
camera one exposure, one image slot and one set of settings for all
its clients, so the provider stops whatever the guider runs on the
camera first, and afterwards re-centres the target and starts a new
run ([Guiding](#guiding)). A pause does not free the camera: a paused
guider keeps exposing, or keeps its lock with `full`, and on resume
does not write again the frame settings the sweep's captures changed.

Where the guide path's focuser sits decides how it is focused:

- **A focuser of its own.** A guide path with its own motorised focuser
  — a separate guide scope, an off-axis guider with a motorised helical
  — is swept in its own right through the guide camera, and carries
  filter offsets of its own when a wheel is in its light path. A guide
  path that shares an upstream focuser with the imaging train and
  keeps its own terminal focuser is this case: its walk sweeps its own
  focuser alone, and leaves the shared one to the imaging train.
- **No focuser of its own.** Such a guide path gets no sweep and
  carries no offsets. Behind a focuser the imaging train holds, it is
  focused by that train's sweep, through the imaging camera, and
  `rp`'s refocus plan refuses a `focus_train` on the guiding train
  ([rp.md § `get_refocus_plan`
  Contract](rp.md#get_refocus_plan-contract)). A fixed-focus guide
  scope is focused by hand: `rp` accepts a camera-only train and
  reports `terminal_focuser_id: null`, and the focus tools refuse it.

A sweep through the guide camera keeps these rules:

- **The refusal of a borrowed focuser.** `determine_filter_offsets` on
  a guiding train is refused, before anything moves and with nothing
  recorded, when the guiding train's terminal focuser is a member of
  another train. `get_train_info` names those trains in
  `terminal_focuser_shared_with`, and any other train is an imaging
  train, since `rp` allows one guiding train. Such a guide path has no
  focuser of its own and no offsets of its own; the imaging train's
  procedure measures the filters through that focuser:
  *"guiding train 'guide' has no focuser of its own: its terminal
  focuser 'main-focuser' is in train 'main', whose sweep focuses it"*.
  An upstream focuser the two trains share is no reason to refuse.
  `pier1`'s guiding train sweeps its Scops OAG, and its lease holds the
  shared EAF with the rest of both trains. `focus_train` on such a
  guiding train fails with `rp`'s refusal of its plan, in the same
  words.
- **The guider.** The provider stops a guider in any state but `idle`
  before the first sweep through the guide camera, and starts guiding
  again afterwards only when it stopped a run ([Guiding](#guiding)).
  Where `rp` has no guider configured, `get_guiding_stats` says so and
  the sweep stops nothing and starts nothing.
- **When.** The stop follows the reads, the sizing, and the refusals
  of a focuser outside its travel and of a grid that cannot be walked,
  so a call refused for any of those leaves guiding as it found it.
  It comes before the sweep's first move.
- **Ordering.** A guiding train's walk moves its own focuser alone,
  so it focuses the guide path behind wherever the shared focuser
  stands: focusing the imaging train before the guiding train is the
  caller's job, and no `focus_train` call orders two trains.

**Real-hardware validation.** On the field rig (a Raspberry Pi 5; the
guiding train `[zwo-eaf, scops-oag, guide camera]`), a 10-step move of
the Scops OAG costs 0.17 s on average and 0.41 s at most
([the run of 2026-10-15](../plans/archive/focus-model-guiding-train-field-rig-run-2026-10.md)).
No sweep through the guide camera is validated on hardware with the
guide camera as a roster camera of `rp`'s and the guider beside it.

### Errors

Tool errors (`isError: true`, one text block) name the cause:

| Condition | Message shape |
|-----------|---------------|
| `rp` cannot be reached at `mcp_server_url` | `rp at <url> is unreachable: …` |
| `rp` accepts the connection and then says nothing | `rp at <url> did not answer within 10s` |
| Unknown train | `train not found: x` (rp's) |
| Train without a focuser or a camera | `train 'x' has no terminal focuser` / `train 'x' has no camera` |
| `filter` on a train without a wheel | `train 'x' has no filter wheel; do not pass filter` |
| Unknown filter name | `filter 'Ha' is not on train 'x' (wheel 'main-fw' has: Luminance, Red, Green, Blue)` |
| Incomplete optics and no configured sweep | `train 'x' has no derived sweep: aperture_mm is unknown; set trains.x.step_size and half_width in focus-model.json or the fact in rp's config` |
| `get_sweep_plan` without `filter` on a train whose wheel cannot be read | `train 'x' cannot preview the filter in the path: wheel 'main-fw' could not be read (get_filter: filter wheel not connected: main-fw); pass filter to preview a named filter without reading the wheel` |
| The sweep failed after every attempt | `not enough stars: …`, `monotonic curve: …` or `poor fit: fit_r_squared 0.412 is below min_fit_r_squared 0.6`, then `; attempts: 2; attempts_log: [{…}]; prediction: {…}; curve_points: [{…}]` — `curve_points` is the last field the sweep writes: a put-back, record or guiding note below may follow it after `; `, so a reader takes one JSON array from the start of what follows `curve_points: ` |
| The put-back itself failed | the sweep's error, then `; the focuser could not be restored to 29740: …` |
| An `rp` tool failed mid-run (device error, aborted exposure) | the `rp` message, after the put-back |
| The caller cancelled | `cancelled: <reason>`, after the put-back |
| The focuser starts outside its configured travel | `the focuser is at 61000, outside its configured travel [0, 60000]; nothing was moved` |
| A second `focus_train`, or a `set_focus_offsets` or `reset_focus_model`, while a run holds the claim | `a focus run is already in progress; wait for it to finish or cancel it` |
| `determine_filter_offsets` on a train without a wheel | `train 'x' has no filter wheel; an offset is a difference between filters` |
| `filters` holding nothing but the reference | `train 'x' has no filter to measure against 'Luminance'` |
| `reference` not among `filters` | `reference 'Ha' is not in filters: Luminance, Red` |
| `rounds` outside its range | `rounds must be between 1 and 5` |
| No filter was measured | `no filter was measured against 'Luminance': 5 of 5 sweeps did not confirm`, or — every sweep having confirmed — `…: 1 confirmed pair produced no difference that fits a focuser position`; either carries `, and 2 of them reached no run in the history` when the store refused a write, the call having no result to name it on; a procedure ending on a device failure or a cancellation carries `; 2 of them reached no run in the history` after its own message, for the same reason |
| The procedure could not put the rig back | the failure, then `; the focuser did not settle at 29740` |
| The caller cancelled after the last sweep | `cancelled: the caller cancelled the procedure`, after the put-back, with nothing written |
| The train changed mid-procedure | `train 'main' changed under the procedure: the camera was 'qhy600' and is 'asi2600'; what it measured are differences through the rig it started on, and no offset is written from them` |
| `calibrate_temperature` with too few runs to fit | `a coefficient needs 5 runs (min_calibration_runs) and train 'main' has 3: of the 12 recorded, 7 did not confirm and 2 carried no temperature reading` |
| `calibrate_temperature` with too few runs since its cut-off | `a coefficient needs 5 runs (min_calibration_runs) and train 'main' has 2: of the 186 recorded, 180 ran before 2026-12-14T00:00:00Z and 4 did not confirm` |
| `calibrate_temperature` with a `since` that names no instant | `since '2026-11-30' is not an RFC 3339 timestamp such as 2026-11-30T00:00:00Z: …`, the parser's reason after the colon |
| `calibrate_temperature` over too narrow a span | `a coefficient needs a temperature span of 3 °C (min_calibration_span_c) and the 6 runs of train 'main' span 1.4 °C`; with both kinds of run fitted, `… span 2 °C within one kind of run, 12 °C together` |
| `calibrate_temperature` on runs no line fits — readings far enough apart that no probe reports them | `the 5 runs of train 'main' do not fit a line: their temperatures span no finite range`, or `… lie too far apart for the sums a line is fitted from` |
| `calibrate_temperature` on a stale record | `train 'main' has a stale focus model: camera_id changed from qhy600 to asi2600; no run measured through the old rig fits this one` |
| `calibrate_temperature` on a train with no record | `train 'main' has no focus model` |
| A plan with a step whose focuser is not its run train's terminal focuser | `train 'guide' has a plan step this provider cannot sweep: focuser 'main-focuser' in train 'main', whose sweep moves 'main-helical'` |
| A `temperature_sensor` on a train whose own focuser reports a temperature (`focus_train`, each sweep of `determine_filter_offsets`, and `set_focus_offsets` and `reset_focus_model` before they write) | `train 'main' names temperature_sensor 'oag-focuser', but its own focuser 'main-focuser' reports a temperature (11.5 °C): a session refocuses on that focuser's readings, so a stand-in would put its baseline on another sensor; remove trains.main.temperature_sensor from focus-model.json` |
| A `temperature_sensor` that names a focuser `rp` does not know (the same calls) | `train 'main' names temperature_sensor 'oag-focusr', which rp does not know (focuser not found: oag-focusr); name a focuser in rp's config, or remove trains.main.temperature_sensor from focus-model.json` |
| `determine_filter_offsets` on a guiding train whose terminal focuser an imaging train has | `guiding train 'guide' has no focuser of its own: its terminal focuser 'main-focuser' is in train 'main', whose sweep focuses it` |
| `focus_train` on a guiding train whose terminal focuser an imaging train has | `rp`'s refusal of the plan, relayed, before anything moves: `guiding train 'guide' has no focuser of its own: its terminal focuser 'main-focuser' is in train 'main', whose sweep focuses it` |
| `stop_guiding` fails | `rp`'s error, relayed, before the step's sweep moves anything; a pause the walk holds for its imaging steps is resumed on the way out |
| `rp` refuses the run's own lease: another workflow's lease holds a device of the walk's trains or the mount | `rp`'s refusal, relayed, naming that lease's holder, before anything moves |
| The re-centre after a sweep through the guide camera failed | `the target could not be re-centred after the sweep through the guide camera: <rp's error>; guiding was left stopped`, after the walk's own error and `; ` when the walk failed |
| The start of guiding after a sweep through the guide camera failed | `guiding was stopped for the sweep through the guide camera and did not start again: <rp's error>`, after the walk's own error and `; ` when the walk failed |
| The run's lease ended mid-run (a release, an operator's force release, the idle window, the unsafe transition, an `rp` restart) | the refused call's error, which carries `lease '<id>' is not held: <why>`, after the put-back the train still allows; a put-back another workflow's lease refuses is named with that lease's holder |
| `reset_focus_model` on a train without a record | `train 'x' has no focus model` |
| `get_focus_runs` with `limit` 0 | `limit must be at least 1` |

A JSON-RPC error from the provider (a malformed argument object) is
relayed by `rp` as that JSON-RPC error.

### Put-back and cancellation

Every `focus_train` body wraps the sweep in the same guard: read the
position before anything moves, run the body, then — on a fit failure
after the last attempt, an equipment error or a cancellation — move
the focuser back to that position and resume guiding if it was paused.
The put-back reads the focuser back and moves again if it is not
there: the sweep's own move is often still in flight when a
cancellation ends the walk, and a move `rp` abandoned part way can
carry the focuser on after the put-back has landed.
A successful run leaves the focuser at its result and needs no
put-back. A failed put-back is named in the error text, never masking
the sweep's own error, and so is a store that cannot take the run:
named after the failure the caller is waiting to read, never
substituted for it. A run missing from the history is what the
morning after cannot see, so it is not left to the log alone. A walk
puts back only the failed step's focuser. The guiding resume runs on
the same uncancellable client as the put-back, after a successful
sweep as well as a failed one, so a cancellation arriving after the
last frame cannot leave corrections paused. So does the release of a
lease the run took, after the rest ([The run's
lease](#the-runs-lease)). The re-centre and the
start of guiding after a sweep through the guide camera do not: a
cancellation is a request to stop the rig, and they run only on a call
that was not cancelled ([Guiding](#guiding)).

A client cancellation (a stopped document, an operator cancel, the
caller's connection dropping) reaches the provider as
`notifications/cancelled` through `rp`'s proxy. The tool body watches
its request token between primitive calls: the in-flight `rp` call is
cancelled with its own `notifications/cancelled` (so `rp` aborts the
exposure or the move instead of finishing it into the void), the body
returns `cancelled: <reason>`, the run is recorded with outcome
`cancelled`, and the put-back runs on a client whose token the
cancellation cannot reach. The body runs on its own task, so the
put-back completes even if the transport has stopped waiting for the
answer.

### Guiding

The provider handles guiding two ways, by which camera a step
measures through.

**A pause around a step through an imaging camera.** When
`get_refocus_plan` reports the train `guide_coupled` — a step run in
an imaging train moves a focuser the guiding train shares — and
`get_guiding_stats` reports `guiding: true`, the body calls
`pause_guiding` (corrections only, `full: false`) before the first move
and `resume_guiding`, under the run's lease, after the confirmation
frame, on the failure path
and on cancellation too. The guide camera keeps exposing; only the
corrections must not chase the moving focuser. A stats read that
fails, or reports not guiding, skips the handshake rather than
blocking the sweep; a failed resume is an error, since a night with
guiding silently left paused must not look like success, and a sweep
whose run was otherwise good is recorded before that error surfaces.
The plan read is the one that does not skip: it is the only thing that
says whether the guiding train shares this focuser, so a plan `rp`
cannot answer fails the call before anything moves. A walk holds its
pause across its imaging steps and resumes it once, after the walk.
`guiding_paused` on the result says
whether the handshake ran.

**A stop and a new start around a step through the guide camera.**

1. Before the first step that captures through the guide camera, after
   that step's refusals, with `get_guiding_stats` reporting any state
   but `idle` ([guider.md § States](guider.md#states)), the provider
   calls `stop_guiding`, which stops the loop, a calibration or
   guiding, whichever runs, and returns once the guider's exposure has
   ended and no pulse is in flight. A loop exposes on the camera as a
   run does, so it is stopped too; only a run — `guiding`, `paused`,
   `star_lost` or `calibrating` — is started again afterwards. The
   state is the test, not the `guiding` flag, which is true in
   `guiding` alone: a walk that paused for its imaging steps finds the
   guider `paused`, and a degrading guide focus is when a guider is
   likeliest to be `star_lost`. A walk that paused releases the pause
   by the stop, and resumes nothing. A stats read that fails stops the
   call before the step moves anything, since `rp` reads the guider
   before no capture and nothing else would keep the sweep's frames
   off a camera the guider may be exposing on.
2. The step's sweep runs under the run's lease, guiding stopped
   ([Sweeps through the guide camera](#sweeps-through-the-guide-camera)).
3. After the put-back, under the same lease, on a walk that focused
   and on one that failed:
   - with `center`, the provider calls `rp`'s `center_on_target` with
     its fields, `{train_id, ra, dec, duration, tolerance_arcsec,
     max_attempts}` ([rp.md § `center_on_target`
     Contract](rp.md#center_on_target-contract)), which removes the
     drift of the unguided minutes;
   - then it calls `start_guiding` with no arguments. The start writes
     the guider's frame settings, as every start from `idle` does,
     selects fresh guide stars and settles. It uses the calibration
     the guider has stored — a focus move does not invalidate it — and
     calibrates again only while it holds no stored record a run can
     use. A calibration made more than 60° from the celestial equator
     serves only its own run and is not stored
     ([guider.md § Calibration](guider.md#calibration)), so a run near
     the pole that calibrated in-run calibrates again after every
     guide refocus, and one that fails at `calibration.max_steps`
     fails the call.
4. A cancelled call neither re-centres nor starts guiding: the caller
   asked the rig to stop, and both are minutes of slews, frames and
   pulses. It puts back, releases a lease it took and answers the
   cancellation, the guider left `idle`; the caller's own cleanup
   decides what runs next. `rp`'s unsafe transition cancels a call in
   flight, since both sweeping tools are gated, and so ends the same
   way.

Without `center` the provider starts guiding where the mount points,
and the field is off by the drift, as after a small dither: an
operator's direct call that names no target gets that. A re-centre or
a start that fails is an error on the call, after the walk's runs are
recorded: a night must not continue unguided, or off its target, while
it looks like a success. A re-centre that fails leaves guiding
stopped rather than starting it off the target, so a caller that
answers a stopped guider by acquiring the target again finds it
stopped. A guider the call did not stop, or stopped only from a loop,
is neither re-centred nor started. The re-centre and the start run on the
caller's client, so a cancellation that lands during either cancels
it: `rp` stops a half-started guider. `guiding_stopped` on the result
says the call stopped guiding and started it again, and `recentred`
carries `center_on_target`'s result, null when no re-centre ran.

## Sweep sizing

The provider derives the sweep from the train's `optics` and the
filter's wavelength before any frame is taken:

```
N          = focal_length_mm / aperture_mm                 focal ratio
ε          = obstruction_ratio                             obstruction_mm / aperture_mm, 0 when unobstructed
c          = 0.5 × sqrt((1 + ε²) / 2)                      half-flux radius of the annular blur
λ_um       = wavelength_nm / 1000                          the filter's wavelength, 550 nm when unknown
CFZ_um     = 4.88 × λ_um × N²                              critical focus zone
cfz_steps  = CFZ_um / microns_per_step
slope      = c × microns_per_step / (N × pixel_size_um)    HFR growth, px per step
hfr_focus  = last_good.hfr for the filter, else 0.5 × seeing_fwhm_arcsec / pixel_scale_arcsec_per_pixel
half_width = ceil(hfr_focus × sqrt(end_ratio² − 1) / slope)
step_size  = max(ceil(2 × half_width / (points − 1)), ceil(cfz_steps / 2))
```

The half width places the sweep ends at `sweep.end_ratio` times the
focused HFR (default 4.0, the middle of the 3–5× band the mainstream
packages size to), using the geometric growth of a defocused star: a
defocus of Δ microns along the axis is a blur circle of Δ/N across, and
the half-flux radius of that disc is `c` times Δ/N. `c` follows from
the central obstruction and nothing else: half the flux of an annulus
of outer radius R and obstruction ratio ε falls inside R·√((1+ε²)/2),
so `c` = 0.5·√((1+ε²)/2) — 0.3536 unobstructed, 0.3734 for an SCT at
ε = 0.34, and 0.5 in the limit. The obstruction pushes the light to
the rim, so an obstructed train's stars grow faster with defocus and
its sweep is narrower. A train whose `rp` config sets no
`obstruction_mm` reports a ratio of 0 and is sized as unobstructed; a
ratio `rp` cannot report, on a train without an aperture, leaves no
focal ratio to size from either.
The step is the width that gives
`sweep.points` samples (default 9) across the sweep, floored at half a
critical focus zone because samples closer together than that measure
the same focus. Every count of steps is worked to a millionth of a
step before it is rounded up, and `cfz_steps` is reported to that
resolution: the facts are decimals — 560 nm, 0.5 µm a step, the 4.88
of the zone itself — which binary floating point carries inexactly, so
a count that is whole in them can compute a hair above it. At f/12.5,
560 nm and 0.5 µm a step the zone is exactly 854 steps and computes as
854.0000000000001, which a bare ceiling would take to a floor of 428
instead of 427. A millionth of a step is far finer than any focuser
moves and far coarser than that residue.
`sweep.seeing_fwhm_arcsec` (default 2.5) stands in for
the focused HFR until the record has one for the filter. Every name in
the block is a field of `get_train_info.optics`; a train's
`step_size` and `half_width` in the config override the derived values
one by one, and a train whose optics are incomplete needs both.

Worked example, the reference rig of the BDD suite: an unobstructed
500 mm f/5 train with a 5.6 µm camera and a 2.5 µm/step focuser at
550 nm has a critical focus zone of 67.1 µm (26.84 steps), a predicted
slope of 3.157 px per 100 steps and a focused HFR of 0.54 px from 2.5″
seeing at 2.31″/px: `half_width` 67, `step_size` 17, 8 points (the
spread of 134 steps holds seven steps of 17, so the grid stops one
short of the nine `sweep.points` allows). With a 50 mm obstruction on
its 100 mm aperture, ε = 0.5 and `c` = 0.3953: the predicted slope is
3.529 px per 100 steps, `half_width` 60, `step_size` 15, 9 points.
The measured wing slope of each run is the check on all of this: a
slope far from the predicted one means a wrong value for an input of
the `slope` line — `microns_per_step`, the focal length or aperture
behind `N`, the pixel size, or the obstruction behind `c` — and
`get_sweep_plan` reports both side by side.

**Real-hardware validation.** On `rig2` (Windows 11, a 530 mm f/5
refractor, a QHY600M with its wheel and a FocusLynx) the derived sweep,
a predicted start and a hand-entered offset on a filter change hold
under a real sky, and the check above catches a wrong input: with
`microns_per_step` as `rp` reads it from the FocusLynx server's
`StepSize`, 1.06985 µm, the runs measure a wing slope about 2.1× the
predicted one and the sweep's ends sit at 5.0–8.1× the focused HFR;
with 2.1 µm configured, the ends sit at 2.9–3.5×
([the rig2 record of 2026-11-04](../validation/2026-11-04-focus-model-rig2-windows/README.md)).

## The predicted start

```
start = anchor.position
      − offset(anchor.filter)
      + offset(filter)
      + coefficient × (temperature_now − anchor.temperature_c)
```

`anchor` is the most recent `last_good` entry of the record, whatever
its filter. Every term the record cannot supply is omitted and named in
`prediction.missing`: no `last_good` means no prediction, and the sweep
starts where the focuser is. When the anchor is on another filter and
either offset is missing, the target filter's own `last_good` entry is
the anchor instead, its offset terms cancelling; without one there is
no prediction, `missing: ["offset"]`. No coefficient or no temperature
reading ([The temperature source](#the-temperature-source)) means no
temperature term, `missing: ["temperature_coefficient"]` or
`["temperature"]`. The offsets are
whole steps; the temperature term is rounded to the nearest step. The
coefficient is what `calibrate_temperature` fits over the record's
confirmed runs, or over those since the cut-off its call named.

The move is one `move_focuser`, so the backlash rules apply and the
sweep's samples and the predicted start are approached from the same
side. A prediction closer to the current position than half a critical
focus zone — `min_prediction_move` steps (default 5) when the optics
are unknown — is not moved to, because the two positions are the same
focus (`skipped: "within 14 steps of the current position"` on the
reference rig of [Sweep sizing](#sweep-sizing), whose half zone is
13.42 steps). The half zone is rounded up to whole steps, which keeps
the comparison exact: a move of whole steps is shorter than 13.42
steps exactly when it is shorter than 14. One
outside the focuser's bounds is not moved to either (`skipped:
"outside the focuser's bounds [0, 60000]"`). The sweep then runs from
the current position.

## The temperature source

Every temperature the provider reads or records comes from one probe:
the train's terminal focuser, or the focuser
`trains.<id>.temperature_sensor` names when the train's own focuser has
none. That one reading serves three purposes:

- it is `temperature_now` in the [predicted start](#the-predicted-start);
- it is the `temperature_c` each run records and each `last_good` entry
  keeps;
- through those, it is what `calibrate_temperature` fits.

So a coefficient is never fitted across two sensors. The source is read
once at the start of each sweep, in `focus_train` and in every sweep
`determine_filter_offsets` runs, through `rp`'s
`get_focuser_temperature`, which reports null for a focuser without a
probe.

- **No `temperature_sensor`.** The reading is the train's terminal
  focuser's. A focuser without a probe, or a read that fails, gives no
  reading.
- **A `temperature_sensor`.** The train's own focuser is read first.
  - *It reports a temperature.* The call is refused before anything
    moves, naming both focusers
    ([Errors](#errors)). A session refocuses when the train's own
    focuser reports a temperature change: `deep_sky.json` compares
    each focus result's `temperature_c` with `temperature_changed`
    events from that focuser. A stand-in on a focuser that has a probe
    would put the baseline on one sensor and the trigger on another.
    The refusal comes before the sweep is planned, so no run is
    recorded.
  - *It reports none.* The named focuser is read, and its reading is
    the sweep's. If the named focuser has no probe either, or its read
    fails, there is no reading. A named focuser `rp` does not know
    (`focuser not found: <id>`) is refused instead, before anything
    moves: a mistyped id would otherwise read as a missing probe on
    every sweep, and go into the record's identity. A stand-in read
    that fails for any other reason is logged as a warning.
  - *Its read fails.* There is no reading at all. The provider cannot
    tell a focuser without a probe from one whose probe failed for a
    moment, so it reads neither.

The setting is **prediction-only**. `rp` still emits
`temperature_changed` per focuser, and the session's refocus rule
still follows the train's own focuser, so a train without a probe gets
no automatic refocus on temperature, whatever it names here. There is
no implicit fallback either: a train that names nothing and has no
probe keeps reporting `missing: ["temperature"]`. A coefficient fitted
to a sensor that lags the tube is worse than none, and its source
would be invisible in the record.

The sensor is part of the record's identity ([Store](#store)). Naming
a stand-in, changing it or removing it makes the record stale, like a
camera swap. The record then predicts nothing until the next write
replaces it, or `reset_focus_model` takes the new sensor on and keeps
the offsets. A write that would take a sensor into the record —
`set_focus_offsets` and `reset_focus_model`, besides the sweeps —
first makes the checks above, so a record never reads fresh under a
sensor every sweep refuses.

## The short focus

A step whose record predicted a start ([The predicted
start](#the-predicted-start)) measures that start before it walks a
sweep. A defocused star's half-flux radius grows along a hyperbola
([The sweep](#the-sweep), step 4), so its square is a parabola in the
focuser's position:

```
h² = a² + s² · (x − x₀)²       a the focused HFR, s the wings' slope (px per step), x₀ focus
```

Three frames fix the three unknowns:

1. The attempt's reference frame, at the step's centre `c` — the
   predicted start, or the focuser's position when the start was not
   moved to. Its HFR is the median of the HFRs its detection measured
   for the stars it listed, and its star count how many it listed.
2. Two frames at `c − d` and `c + d`, `d` being `0.6 × half_width`
   rounded to a step: about 2.7 times the focused HFR on the sizing's
   geometry, far enough out that each wing grows at the slope. They are
   walked in the focuser's approach direction and measured on the list,
   as the sweep's frames are.

The parabola through the three gives `x₀`, `a` and `s`. Seeing enters
through `a` alone, and the two wings' difference, which carries `x₀`,
is free of it.

The short focus holds when every one of these does, and the name in
brackets is the `fallback` the result and the record give when one
does not:

- both wings lie inside the focuser's bounds, judged before either is
  moved to (`bounds`);
- each of the three frames measured at least two listed stars, with a
  finite HFR (`sparse`). The reference frame is judged first, so one
  that listed fewer takes no wing frame;
- the parabola opens upward (`flat`);
- its vertex lies within `d / 2` of `c` (`outside`). Further out, one
  wing sits near focus and the vertex is an extrapolation;
- when the optics predict a slope, `s` lies between two thirds and one
  and a half times it (`slope`). A slope that far off is a frame spoiled
  by cloud or wind, not a defocus curve;
- the confirmation frame at `x₀`, rounded to a step, is accepted by the
  sweep's rule ([The sweep](#the-sweep), step 5), held against the
  lowest of the three frames (`confirmation`).

A short focus that holds ends the step: the focuser is at the
confirmation frame's position, and the run is recorded as `confirmed`,
method `short` ([Store](#store)). One that does not hold walks the
sweep's first attempt from where it is, on the same reference frame
and the same list. Its frames are recorded in `short`, not fitted, so
the worst case is the sweep the step would have run anyway plus the
two wing frames, and the confirmation frame when it was taken.

That attempt's grid centres on `c`, except after `outside` with a
slope that, when the optics predict one, lies inside the band the
`slope` gate judges. The three frames then say which side of `c` focus
lies, so the grid centres on the vertex rounded to a step, no further
than one half width from `c` and inside the focuser's bounds, and the
result and the record give that centre as `short.grid_centre`. The
vertex leans toward `c` rather than past focus (the `rig2` evidence
below), so focus sits inside the moved grid. The cap is there because
the three frames span only `2d`: a vertex further out is a longer
extrapolation than the sweep makes from its own grid, and a grid
capped at one half width still holds `c`. A focus further out than
that leaves that grid monotonic, and the sweep's retry, which
extrapolates from the whole grid, moves it on ([The sweep](#the-sweep),
step 6). A moved grid that would hold fewer than `min_fit_points`
positions inside the focuser's bounds stays at `c`. The other
fallbacks leave the grid at `c`: a `slope` fallback, and an `outside`
one whose slope misses that band, reads frames that cloud or wind
spoiled (a reference frame blurred at `c` throws the vertex far out),
a `confirmation` vertex lies within `d / 2` of
`c`, where the grid at `c` already brackets it, and `flat`, `sparse`
and `bounds` give no vertex.

Every `focus_train` step that has a prediction tries it, whatever the
focus is for: a filter change, a refocus on temperature or frame
count, an HFR rule's, a meridian flip's or an acquisition's. A focus
that moved further than the gate allows costs its two wing frames
before the sweep. `determine_filter_offsets` never tries it
([`determine_filter_offsets`](#determine_filter_offsets-train_id-filters-reference-rounds-center-lease_id)),
and `calibrate_temperature` fits the short runs beside the sweeps,
about an intercept of their own
([`calibrate_temperature`](#calibrate_temperature-train_id-since)).

On `rig2`, scored against the mean of the sweeps either side of each
(20 short focuses on L), a short focus that starts up to 40 steps from
focus lands within 4.3 steps of the sweeps, in 43 s against a sweep's
105 s. One that starts 70 steps out, with `d` at 64, places focus 11–13
steps toward its start, which the `outside` gate sends to the sweep.
Its fitted slope reads 4.1–5.0 pixels per 100 steps, against 3.95
predicted
(https://github.com/rusty-photon/rusty-photon/issues/2060#issuecomment-7901931303).

## The sweep

The V-curve, driven through `rp`'s primitives: `move_focuser`,
`capture` and `measure_stars`. `rp` has no focus sweep of its own, so
every sweep of every train, through an imaging camera or the guide
camera, follows these rules:

1. The grid is `centre ± half_width` in `step_size` increments, clamped
   to the focuser's bounds (points outside are dropped, not coerced;
   where `rp`'s config sets no bounds they are the driver's travel, `0`
   to `MaxStep` — [rp.md § Focuser Tool
   Details](rp.md#focuser-tool-details)),
   walked in the focuser's backlash approach direction so every sample
   is reached from the side of the final move; a grid with fewer than
   `min_fit_points` positions is an error before any motion — checked
   around the centre the sweep will use, before the move to the
   predicted start — and so is one spanning more than 1000 positions,
   counted before the bounds clamp anything.
2. The star list. Before it walks its grid, each attempt takes a
   reference frame — the first attempt where the prediction left the
   focuser, which is its centre unless an `outside` short focus moved
   its grid ([The short focus](#the-short-focus)), a retry at its own
   centre after a move there — with `capture` on the train and `measure_stars` on the document,
   detecting with the train's `min_area`, `max_area` and
   `threshold_sigma`. The list is the stars of that frame whose `hfr`
   lies within half the frame's median `hfr` of it, as `{x, y,
   radius}`: CCDciel's filter, which leaves out the saturated cores of a
   frame at focus, reading large, and hot pixels and artefacts, reading
   small. Every frame of the attempt then measures those stars and no
   others ([rp.md § `measure_stars` Contract](rp.md#measure_stars-contract),
   the `stars` input), and the array each call returns is the list the
   next one passes, so each star is looked for where it was last seen
   and the drift of a sweep is followed. A star list is what makes a
   sample's star count mean something: detection loses the faint stars
   as the blur spreads their light (on rig2 the count falls as
   HFR^−1.7 to HFR^−2.5), while an aperture placed on a star already
   known keeps it, so the count says how many of the same stars were
   measurable at that focus, not how bright the field looked there.
   A reference frame with no stars leaves the list empty: the
   attempt still walks its grid and records each frame, every point
   starless, and ends `not_enough_stars`, and its retry takes a new
   reference frame.
3. Per point: `move_focuser`, then `capture` on the train and
   `measure_stars` on the document with the list, `frames_per_step`
   times. The point's position is the one `move_focuser` reports
   reaching, which is the target unless the focuser settled idle short
   of it ([rp.md § Focuser Tool Details](rp.md#focuser-tool-details)). A
   frame's HFR is the median aperture HFR over the listed stars it
   measured and its star count how many it measured; a point's HFR is
   the median of its frames' HFRs over the frames that measured any,
   its `star_count` the median of their counts, its `document_id` the
   last frame's. A point with no listed star measured, or a non-finite
   HFR, is recorded with `hfr: null` and enters nothing; a point with
   one is `rejected: "sparse"`, because one star's HFR is that star's
   and not the focus's (Hocus Focus's floor). Fewer than
   `min_fit_points` accepted points is `not_enough_stars`. A frame
   whose stars are about as large as `max_area` allows is measured by
   the listed stars under the cap and reads low, but it measures few of
   them, and the fit weighs it by that count: on rig2's 2026-09-08 fine
   sweep at `max_area` 500, the frame at 14.6 px reads 12.3 px on 5
   stars against its neighbours' 800, and the vertex holds.
4. The fit: the hyperbola `hfr = a·√(1 + ((x − x₀)/b)²)` in HFR
   against position, weighted by star count — the listed stars each
   point measured — with `fit_r_squared` its
   weighted coefficient of determination over the accepted samples,
   clamped to `[0, 1]`. The hyperbola is the defocus curve itself, not
   a shape chosen to fit one rig: a defocused star is a cone of
   light whose half-flux radius grows by `a/b` pixels a step either
   side of focus — the slope [Sweep sizing](#sweep-sizing) predicts —
   rounded off near focus at `a`, the HFR that seeing and the optics
   leave. The fit is
   [`rp-focus-curve`](../crates/rp-focus-curve.md)'s. `best_position` is `x₀` rounded to a
   step, and `best_hfr` is `a`, the fitted HFR there. That is 0 when the
   fit is the nearest V (below), whose samples never showed the floor;
   the measured `hfr` is the one to read.
   `monotonic_curve` when the accepted samples sit at fewer than three
   positions, when their squared HFRs do not turn upward or the fit
   flattens to a constant (a curve with no minimum to find), or when
   `x₀` falls outside the positions the accepted samples were measured
   at, whatever the R²: samples that
   walked one wing fit a hyperbola well with its centre extrapolated
   past their end. The grid has been walked by then; it is the fitted
   position that is never visited.
   Three accepted samples, which only a `min_fit_points` of 3 lets
   through, are fitted exactly when a hyperbola passes through them,
   at R² 1. When none does, because the wings are steeper than any
   rounded floor allows, the fit is the nearest V, `a` 0, at an R²
   below 1. Either is a fit, not a failure.
   `trains.<id>.min_fit_r_squared`, unset by default, rejects a fit
   whose R² is below it as `poor_fit`, once `x₀` has passed the bound
   above. A rejection is a fit failure like the other two: the run
   records `poor_fit` with the `fit_r_squared` it was refused on and
   every curve point, and the retry walks the same grid (step 6).
   Unset, the quality is reported and never enforced, because how clean
   a real sweep looks is a property of the rig. A train's own runs
   are what justify a number for that train.
5. Confirmation: move to the vertex, one more frame, measured with the
   list; accepted when it measures at least two listed stars and at
   most `(1 + confirmation_tolerance)` times the lowest accepted
   sample. `confirmation.rejected` says why it was not: `starless` (no
   listed star measured), `sparse` (one) or `worse` (above the
   tolerance), `null` when accepted. Measuring the list here is what
   makes the comparison fair: the frame is held against samples of the
   same stars, so a frame at focus that detection would find nearly
   empty — on rig2, `min_area` 40 drops the compact stars at focus,
   and the 2026-09-26 sizing sweep's confirmation frame detects 2 —
   still measures its six listed stars, at 0.93 px against the lowest
   sample's 1.03. A rejected confirmation is logged at `warn` — the
   vertex, where the frame was taken, its HFR and listed stars
   measured, the reason, the lowest accepted sample, the HFR the frame
   had to come in under and the frame's document — and the run records
   the frame and its verdict whatever happens next ([Store](#store)).
   Rejected → the focuser moves to that lowest sample's
   position and the result says `confirmed: false`; a fallback move
   that settles short takes one more frame, measured with the list, so
   the reported position and HFR are always a pair that was measured
   together, and a frame with no listed star measured there fails the
   run rather than reporting another position's focus quality.
6. Retry: a failed fit is repeated while attempts remain, up to
   `max_attempts`, and where the next grid sits depends on what the
   failed one said about focus:
   - After `monotonic_curve` the grid shifts toward whichever end of
     the accepted samples the lowest one sits nearer: the curve fell
     toward that end, so focus lies past it. The ends are the
     samples', never the grid's centre: a grid a bound clipped,
     or one whose frames on one side of the centre all lost their stars
     to a passing cloud, holds every accepted sample on one side of a
     centre they were never measured around, and a comparison with the
     centre names the wrong side. The grid stays where it is when the
     lowest sample sits midway between the ends, and when a point that
     is not accepted — sparse or starless — lies past the end it sits
     nearer: HFR falling toward that point puts it nearer focus than
     any accepted sample, so the sky took its stars, not the far wing
     leaving the detector's band, and the frames that would place
     focus are ones the grid already walks. With focus near the lowest
     sample, as a good prediction leaves it, a shift gains nothing: half
     a width would start the next grid at focus, where a curve fitted
     through its one wing puts its centre past the samples again, and
     the vertex the remaining wing extrapolates would at best recentre
     the grid on positions it already walks. The same grid, under a
     cleared sky, fits.

     How far the grid shifts is the fit's to say. A hyperbola that
     fitted the samples with its vertex past that end centres the next
     grid on the vertex, but at most three half widths from the centre
     that failed. The wing a sweep walks fixes the slope the defocus
     curve falls along, so the extrapolation lands near focus: the
     focused HFR the wing never sees moves the vertex by less than that
     HFR over the slope, about 22 steps on rig2, and the scatter of the
     wing's samples adds to that — rig2's R sweeps of 2026-11-05,
     started 149–201 steps from focus at a half width of 86,
     extrapolated vertices within 36 steps of the 29572 a sweep around
     focus confirmed that night. Three half widths put the next grid a
     grid's width past the end of the one that failed, and further out
     than that the fit is guessing; the grid walked there reaches focus
     about another half width out, so one retry reaches about four half
     widths from the centre that failed — for R on rig2, 326 steps
     above it and 344 below, since its grid ends 18 steps short of its
     half width above its centre. The cap is measured from the centre,
     not from the samples' end, so that the reach either way differs by
     no more than that shortfall. When the fit placed no vertex — the
     samples sit at fewer than three positions, their squared HFRs do
     not turn upward, or the curve flattened — or placed it past the
     other end, which the lowest sample contradicts, the centre moves
     by `half_width`. Half
     a width alone reaches focus on the next attempt only while focus
     lies within about two half widths of the centre that failed.
   - After `not_enough_stars` the grid is the same one, unless the
     attempt's points — ordered by position, sparse and starless
     points alike counted as not accepted — say focus lies past one
     end. They do when at least two points are accepted and at least
     one is not, every point that is not accepted lies beyond all the
     accepted ones on one side, and the accepted HFRs rise strictly
     toward that side, each above the one before it. Stars running
     out on one side only is the far wing leaving the detector's band,
     and HFR falling away from it is focus lying past the other end,
     so the centre moves by `half_width` away from the starved side,
     toward the end holding the lowest accepted sample, the side read
     from the samples alone as after `monotonic_curve`. Anything else
     keeps the grid:
     points that are not accepted on both sides or among the accepted
     ones, accepted HFRs that tie or turn, a single accepted point.
     The samples do not agree on a side then, and the same grid is
     the retry every mainstream package makes when a sweep runs short
     of stars — a sky that thinned for a frame or two recovers on it.
     The test is strict on purpose: a shift costs a whole grid of
     exposures, and the one that went the wrong way would have spent
     the attempt a same-grid retry could have won.
   - After `poor_fit` the grid is the same one. The curve has its
     minimum among the samples, just not a V-shaped enough one for
     the threshold, so there is no side to shift toward, and the next
     walk measures the same focus again under the next frames' sky.
   - The shift is clamped to the focuser's bounds. A shift the bounds
     absorb whole repeats the grid, and a retry whose shifted grid
     would hold fewer than `min_fit_points` positions is not made: the
     run ends on the attempt that just failed.

   Only the last failure puts the focuser back. The result reports
   `attempts` and `wing_slope`, the steeper wing's least-squares slope
   in pixels per 100 steps, fitted on the attempt that produced the
   result; `curve_points` carries every attempt's samples, in the
   order they were measured.
7. The attempts log: every attempt that fails to fit is logged at
   `warn` — its outcome, the grid it walked and the one that comes
   next or why none does, its accepted, sparse and starless counts,
   and how many stars its reference frame listed — and becomes one
   `attempts_log` entry. The result carries
   the log, the error of a run that failed to fit carries it, and the
   recorded run carries it whatever ended the run — a device error or a
   cancellation keeps its log in the record only, its error being the
   failure that stopped it:

   ```jsonc
   { "attempt": 1, "outcome": "not_enough_stars",
     "error": "not enough stars: only 3 of 5 required samples are accepted (non-null HFR, past the sparse gate)",
     "centre": 30200, "listed": 41, "points": 9, "accepted": 3, "sparse": 4, "starless": 2,
     "retry": "shift", "next_centre": 29800 }
   ```

   `listed` is 0 when the reference frame showed no stars, which is
   what made every point of that attempt starless.

   `outcome` is `not_enough_stars`, `monotonic_curve` or `poor_fit`,
   and `error` the failure in words — for `poor_fit`, the R² and the
   threshold it fell below:
   `poor fit: fit_r_squared 0.412 is below min_fit_r_squared 0.6`.
   `points` is how many of the run's
   `curve_points` the attempt measured: the run's array holds every
   attempt's in order, so the entries' counts split it. `retry` is what
   the run did next — `same_grid`; `shift`, to `next_centre`;
   `shift_absorbed`, a shift the focuser's bounds took back whole, so
   the same grid again; `grid_too_small`, the shifted grid could not be
   walked, `next_centre` naming where it would have been, and the run
   ended; or `no_attempts_left`, with `next_centre` null. A successful
   run's log holds the attempts before the one that fitted, a failed
   run's every attempt, the last one ending the run, and a run a
   device error or a cancellation stopped the attempts that failed to
   fit before it.

Cancellation is checked between primitive calls. The provider's BDD
runs the sweep against the OmniSim focuser and camera, whose frames
have no stars: the grid walk, the gate, the retry, the put-back, the
record and the guiding handshake are exercised end to end, and the fit,
the confirmation, the sizing and the prediction are pinned by unit
tests over recorded and synthetic sweeps.

## Store

One redb file, `focus-model.redb`, with the `rp-targets` conventions
([rp-targets.md](../crates/rp-targets.md)): a `meta` table carrying
`schema_version`, serde-tolerant record values (a field this build adds
defaults when absent; a field this build does not know is ignored on
read and dropped when the record is rewritten), a refusal to open a
file written by a newer build.

- **Path.** `store_path` when set; otherwise the platform state
  directory — `/var/lib/rusty-photon/focus-model/` on Linux (the
  packaged unit's `StateDirectory=`), `%PROGRAMDATA%\rusty-photon\focus-model\`
  on Windows, `~/Library/Application Support/rusty-photon/focus-model/`
  on macOS — resolved through `rusty-photon-config`. The parent
  directory is created on open.
- **Key.** The train id. Offsets, the reference and the temperature
  model describe one optical train together and go stale together.
- **Record.** `train_id`; the identity — `focuser_id` (the terminal
  focuser), `camera_id`, `filters` (the wheel's names at write time, or
  null) and `optics`, every optical fact the sizing reads as the train
  reported it: `{focal_length_mm, aperture_mm, obstruction_mm,
  microns_per_step, pixel_size_um, filter_wavelengths_nm}`, the last a
  filter name → nanometres-or-null map — the whole block null on a
  record written before the store kept it; `temperature_sensor`, the
  focuser `trains.<id>.temperature_sensor` named when the readings were
  taken, null for the train's own terminal focuser (null on a record
  written before the store kept it too, whose readings all came from
  the train's own focuser); `reference_filter` (or
  null); `offsets` (filter name → steps
  relative to the reference, the reference at 0);
  `temperature_coefficient` (steps per °C, or null) with
  `coefficient_runs`, `coefficient_span_c`, `coefficient_offsets`
  (the offsets the fit subtracted, empty when it needed none) and
  `coefficient_since` (the cut-off the fit was given, RFC 3339 UTC, or
  null when it was fitted over every run);
  `last_good`, a list of
  `{filter, position, temperature_c, hfr, at}` with one entry per
  filter (`filter` null on a filterless train), the most recent
  confirmed result on that filter; `runs`, the most recent `runs_kept`
  runs, newest last; `updated_at` (RFC 3339, UTC).
- **A run.** `{at, filter, outcome, error, method, short, position, hfr,
  best_position, best_hfr, fit_r_squared, samples_used, attempts,
  wing_slope, temperature_c, step_size, half_width, sweep_source,
  prediction, attempts_log, reference, confirmation, curve_points}`.
  `method` and `short` are the result's ([`focus_train`](#focus_train-train_id-filter-center-lease_id)):
  a record without them reads as `method` `sweep` and `short` null. A
  run whose short focus held carries its three frames as
  `curve_points`, its parabola's vertex rounded to a step as
  `best_position`, `best_hfr` the parabola's `focused_hfr`,
  `fit_r_squared` 1 (a parabola passes through three points exactly),
  `samples_used` 3, `attempts` 1 and no `wing_slope`, its slope being
  `short.slope`. `outcome` is `confirmed`, `fallback`,
  `not_enough_stars`, `monotonic_curve`, `poor_fit`, `cancelled` or
  `error` (the text in `error`); a failed run is null where it
  measured nothing, and a `poor_fit` run carries the `fit_r_squared`
  its last attempt was refused on. A run a device error or a
  cancellation stopped after its fit held — on the move to the vertex,
  the confirmation frame, the fallback move or the frame a short
  landing takes — keeps the fit: `best_position`, `best_hfr`,
  `fit_r_squared`, `samples_used`, `attempts` and `wing_slope`, its
  `position` and `hfr` null, since the focuser is put back ([Put-back
  and cancellation](#put-back-and-cancellation)).
  `outcome` and `error` name how the run ended; `attempts_log` names,
  for every attempt that failed to fit, why it failed and what the
  sweep did next ([The sweep](#the-sweep), step 7) — empty for a run
  whose first fit held, and on a run recorded before the log existed.
  `reference` is the result's `{position, document_id, listed}` for the
  attempt that ended the run. It is null when that attempt took none —
  a run stopped before its first reference frame, or a retry whose
  reference frame a device error or a cancellation stopped, the earlier
  attempts' `centre` and `listed` being in `attempts_log` — and on a
  run recorded before the star list existed.
  `confirmation` is the result's `{position, document_id, hfr,
  star_count, accepted, rejected}`: the frame at the vertex and its
  verdict, on every run that took one — `confirmed` and `fallback`,
  and a run a device error or a cancellation stopped after it, on the
  fallback move or the frame a short landing takes. A `fallback` run's
  `hfr` is that of the lowest sample it fell back to, so this is the
  only place the frame that was rejected, and why, is kept. It is null
  on a run whose fit never held, on a run stopped before its
  confirmation frame was measured, and on a run recorded before the
  record kept it.
  The curve points are `{position, hfr, star_count, document_id,
  rejected}` as the sweep measured them — every attempt's, and the
  partial walk of a run a device error or a cancellation stopped; the
  frame stays in `rp`'s
  document store under its own eviction policy and the `document_id`
  is the cross-reference for as long as the FITS sits on disk.
- **Retention.** Nothing ages out by time: an old focus position is a
  measured position, and the temperature term is what corrects for the
  time since. The cap is `runs_kept` (default 500, a season, under a
  megabyte per train at the default nine-point sweep), and a second
  cap of 100 000 samples across the history for the coarse grids and
  repeated attempts that would otherwise multiply past it; the oldest
  runs go first under either, and the newest run is kept whole.
- **Staleness.** A record is stale when `focuser_id`, `camera_id`, the
  filter-name set or one of its optical facts differs from what
  `get_train_info` reports now, or its `temperature_sensor` differs
  from the one the train's config names now ([The temperature
  source](#the-temperature-source)). The filters are a set: the same names
  in another wheel order are the same optics, and every offset and
  last good focus is keyed by name, not by position. The optical
  facts follow two rules:
  - *An unknown is not a change.* `focal_length_mm`, `aperture_mm`,
    `microns_per_step` and `pixel_size_um` are compared only when the
    record and the train both know them. A camera that has not
    reported its pixel size, a driver without `StepSize`, a config
    that dropped the aperture, and a record that holds no `optics` at
    all, written before the store kept them, are each compared on
    nothing. A read that failed once must not reset a season of runs.
  - *An omission stands for the value the sizing reads.* No
    `obstruction_mm` is an obstruction of 0, and a filter without a
    wavelength is sized at 550 nm, so each is compared as that value:
    configuring an obstruction, or a wavelength other than 550 nm, is
    a change, and writing down the 0 or the 550 nm the sizing already
    assumed is none. The wavelengths compared are those of the
    filters both sides hold (a filter only one side holds is the
    filter set's change).

  Each changed field is named as `<field> changed from <recorded> to
  <current>`, in the order each side reported, a missing value written
  `none`: `aperture_mm changed from 90 to 100`, `obstruction_mm changed
  from none to 68`. The wavelengths are one field naming only the
  filters whose wavelength moved, each as `<filter> <nm>`:
  `filter_wavelengths_nm changed from Ha 656 to Ha 656.3`. The sensor
  is compared as written, null included: `temperature_sensor changed
  from none to oag-focuser`. A
  stale record predicts nothing and is replaced by the next write:
  `focus_train` writes a fresh record holding that run
  alone and reports `model: "reset: …"`; `set_focus_offsets` writes a
  fresh record holding the offsets alone. Until then `get_focus_model`
  shows the old record with the stale fields.
- **Writes.** Every write is a read-modify-write under one lock, and
  reads the record as it stands at write time rather than the copy the
  call loaded before its sweep: a run that took ten minutes must not
  overwrite what was written while it walked. A run, or an offsets
  write by hand or by the procedure, into a record that is not stale
  also brings its `optics` up to date: a fact the
  record did not know and the train now reports is taken on, and one
  the train no longer reports is kept, so the identity only ever
  fills in. A fresh record, and the one `reset_focus_model` adopts,
  take the train's optics and its configured `temperature_sensor` as
  they stand. `focus_train` appends a
  run and, on a confirmed result, the filter's `last_good` entry; `set_focus_offsets` writes the
  reference and offsets; `reset_focus_model` drops the runs,
  `last_good` and the coefficient. `determine_filter_offsets` appends each sweep's run and last good
  focus as the sweep itself does, and writes the reference and the
  offsets once, at the end, from what confirmed — merging into the
  offsets already stored when the reference is the one they were
  measured against, replacing them when it is not.
  `calibrate_temperature` writes the
  coefficient with the run count, the temperature span, the
  offsets it was fitted with and its cut-off, and touches nothing else. A write that
  moves one of those offsets — by hand or at the end of an offsets
  procedure — drops the coefficient with them: the fit subtracted
  them to put its runs on one scale, so under new ones it describes a
  scale the record no longer keeps. The runs stay, so re-fitting is
  one call. `get_focus_model`,
  `get_focus_runs` and `get_sweep_plan` never write.

## Configuration

The config file is required (`ConditionPathExists` on the packaged
unit): `mcp_server_url` has no sensible default. Run by the Windows SCM
without the file, the service stops at once with exit code 0, which the
failure actions leave alone (`ServiceRunner::condition_path_exists`;
[ADR-025](../decisions/025-config-gated-services-gate-themselves-on-windows.md)).
Run standalone, `--config` names it; when omitted the path resolves to
the platform default (`~/.config/rusty-photon/focus-model.json` on
Linux, `%PROGRAMDATA%\rusty-photon\focus-model.json` on Windows) via
`rusty-photon-config`.

```json
{
  "server": { "port": 11173, "bind_address": "0.0.0.0", "tls": null, "auth": null, "advertised_url": null },
  "mcp_server_url": "https://localhost:11115/mcp",
  "service_auth": { "username": "observatory", "password": "secret" },
  "ca_cert": "/etc/rusty-photon/pki/ca.pem",
  "sweep": { "end_ratio": 4.0, "points": 9, "seeing_fwhm_arcsec": 2.5 },
  "trains": {
    "imaging": {
      "duration": "3s", "min_area": 4, "max_area": 500,
      "threshold_sigma": null, "frames_per_step": 1,
      "min_fit_points": 5, "min_fit_r_squared": null,
      "temperature_sensor": null,
      "confirmation_tolerance": 0.25, "max_attempts": 2,
      "step_size": null, "half_width": null
    }
  },
  "min_prediction_move": 5,
  "min_calibration_runs": 5,
  "min_calibration_span_c": 3.0,
  "runs_kept": 500,
  "store_path": null
}
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `server` | object | `{ "port": 11173 }` | The shared `AdvertisingServerConfig` (`rusty-photon-server-config`): `port`, `bind_address`, optional `tls` / `auth` / `advertised_url`. `tls` and `auth` guard `/mcp` and `/health` alike; `advertised_url`, an `http://` or `https://` URL checked at load, admits its authority to the `/mcp` `Host` allowlist ([Transport](#transport)) |
| `mcp_server_url` | string | required | `rp`'s MCP endpoint, dialed per tool call |
| `service_auth` | object or null | null | HTTP Basic credential presented to `rp` — the observatory credential; sent only over verified HTTPS |
| `ca_cert` | string or null | null | PEM CA path used to trust a TLS-enabled `rp` |
| `sweep.end_ratio` | float | 4.0 | Where the sweep ends, as a multiple of the focused HFR; greater than 1 |
| `sweep.points` | int | 9 | Samples the derived step aims for across the sweep; at least 3. The critical-focus-zone floor on the step can leave the grid with fewer, which is what the plan's `points` reports |
| `sweep.seeing_fwhm_arcsec` | float | 2.5 | The focused HFR's stand-in until a filter has a last good focus; positive |
| `trains.<id>.duration` | humantime | `"3s"` | Per-frame exposure |
| `trains.<id>.min_area` / `max_area` | int | 4 / 500 | Star detection area bounds passed to `measure_stars` for the reference frame ([The sweep](#the-sweep), step 2); `max_area` also bounds the stars it measures, whose half-flux disc must fit in it (an HFR of at most 12.6 px at 500 — [rp.md § `measure_basic` Contract](rp.md#measure_basic-contract)) |
| `trains.<id>.threshold_sigma` | float or null | null | Detection threshold; null leaves `rp`'s default |
| `trains.<id>.frames_per_step` | int | 1 | Frames measured per grid point; 1 to 20 |
| `trains.<id>.min_fit_points` | int | 5 | Accepted samples the fit needs; at least 3 |
| `trains.<id>.min_fit_r_squared` | float or null | null | The fit-quality floor, in `[0, 1]`: a fit whose R² is below it fails as `poor_fit` ([The sweep](#the-sweep), step 4). Null reports the R² and enforces nothing. The ends are legal and mean what they say: 0 accepts every fit, the same as null but written down, and 1 accepts only an exact one |
| `trains.<id>.temperature_sensor` | string or null | null | The id of another focuser in `rp` whose temperature probe stands in for the train's own focuser, which has none ([The temperature source](#the-temperature-source)). The operator asserts that the reading represents this train's thermal path. A train whose own focuser reports a temperature refuses every sweep while this is set, and so does an id `rp` does not know. Part of the record's identity. Not empty, and not padded with spaces |
| `trains.<id>.confirmation_tolerance` | float | 0.25 | How much worse than the lowest sample the confirmation frame may measure; at least 0 |
| `trains.<id>.max_attempts` | int | 2 | Sweeps a run may make; 1 to 5 |
| `trains.<id>.step_size` / `half_width` | int or null | null | Override the derived sweep; positive |
| `min_prediction_move` | int | 5 | The smallest prediction worth moving to when the optics are unknown; at least 1 |
| `min_calibration_runs` | int | 5 | Runs `calibrate_temperature` needs before it fits a coefficient; at least 3 |
| `min_calibration_span_c` | float | 3.0 | The temperature range in °C those runs must cover — within one kind of run when sweeps and short focuses are both fitted; a finite positive number |
| `runs_kept` | int | 500 | Runs kept per train; at least 1 |
| `store_path` | string or null | null | Override for the redb file (see [Store](#store)) |

`trains` is keyed by `rp`'s train id and holds what the sweep needs
that is not a fact of the optics. A train absent from the map uses
every default and must have complete optics. Every bound above is
checked at load (parse-don't-validate): a bad value fails startup
naming the field. `--port` / `--bind-address` override `server.port` /
`server.bind_address` from the command line. Unknown keys fail the
load (`deny_unknown_fields`). That includes `trains.<id>.min_star_fraction`:
the sweep has no relative star-count gate, because its fixed star list
measures the same stars at every point ([The sweep](#the-sweep), step
2), so a config that sets it fails at load naming the field, and
deleting the line is the whole fix.

`focus-model doctor [--config <file>] [--json]` diagnoses the config
read-only through the same load path — [doctor.md § Per-service
doctors](doctor.md). Doctor `--fix` wires `service_auth` and `ca_cert`,
and moves `mcp_server_url` to `https://` once `rp` serves TLS, like
every other MCP client of `rp`.

### Registration in `rp`

`rp` learns about the provider from a `plugins[]` entry
([rp.md § Tool Provider Registration](rp.md#tool-provider-registration)).
The registration carries the gate opt-out of the six tools that move
nothing — `focus_train` and `determine_filter_offsets` are left gated,
a provider tool's default ([Tools](#tools)) — the `focus_tools`
declaration that makes `rp` bracket `focus_train` with the focus
events, and the dependency list:

```json
{
  "name": "focus-model",
  "type": "tool_provider",
  "mcp_server_url": "https://localhost:11173/mcp",
  "auth": { "username": "observatory", "password": "secret" },
  "gate": {
    "calibrate_temperature": "none", "get_sweep_plan": "none",
    "get_focus_model": "none", "get_focus_runs": "none",
    "set_focus_offsets": "none", "reset_focus_model": "none"
  },
  "focus_tools": { "focus_train": "train_id" },
  "requires_tools": [
    "get_train_info", "get_refocus_plan", "get_focuser_position",
    "get_focuser_temperature", "move_focuser", "get_filter", "set_filter",
    "capture", "measure_stars", "get_guiding_stats", "pause_guiding",
    "resume_guiding", "stop_guiding", "start_guiding", "center_on_target",
    "acquire_train_lease", "release_train_lease"
  ]
}
```

The `rp` tools the provider calls are exactly the `requires_tools`
list. The train's optical facts — `aperture_mm`, the filters'
`wavelength_nm`, the focuser's `microns_per_step` — live in `rp`'s
config ([rp.md § Train optics](rp.md#train-optics)).

## Module Structure

```
services/focus-model/src/
  main.rs            CLI entry point (clap + ServiceRunner)
  lib.rs             ServerBuilder / BoundServer; the MCP Host allowlist
  config.rs          Config (server, rp client, sweep and per-train knobs, store_path); typed bounds
  doctor.rs          `doctor` subcommand
  error.rs           FocusModelError (thiserror)
  store.rs           FocusStore (redb), FocusRecord, FocusRun, LastGood, staleness, the cap
  mcp_client.rs      McpClient: rp-mcp-client wrapper; cancellable calls; FocusRig impl
  sizing.rs          The sweep derivation from the optics and the sweep plan
  lease.rs           The run's train lease: its id, the caller's or one taken for the run's trains and the mount, the not-held refusal
  prediction.rs      The predicted start
  sweep.rs           Grid, star list, gate, the fit's bound and threshold, confirmation, retry — the V-curve;
                     the hyperbola itself is rp-focus-curve's
  offsets.rs         The offsets procedure: rounds, differences, medians
  calibration.rs     The temperature fit: the candidate runs, the least squares, the write
  workflow.rs        FocusRig trait; train resolution; the focus_train walk; the stop, re-centre and
                     start around a sweep through the guide camera; the lease around the run; the guard, the record update;
                     the read and write tool bodies
  tools.rs           rmcp ServerHandler: the eight #[tool]s, progress relay, cancellation
  routes.rs          Axum router: GET /health, /mcp
```

## Testing Strategy

Testing follows the conventions in `docs/skills/testing.md`.

### BDD Tests (Cucumber)

`services/focus-model/tests/features/focus_tools.feature` runs the real
three-process topology — OmniSim, focus-model, `rp` with the provider
registered and `focus_train` declared as a focus tool — and calls the
tools **through `rp`'s proxy** with the harness MCP client, exactly as
a document would. The provider is started before `rp` (it must answer
`tools/list` on its own) with `rp`'s port pinned in advance. The
train's block pins a detection threshold no simulator frame can clear
(`docs/skills/testing.md` §5.13), so every sweep ends in
`not_enough_stars`; the scenarios assert what that path exercises: the
tools appear in the catalog, `focus_train` and
`determine_filter_offsets` gated and the other six ungated; `get_sweep_plan` derives the
worked example's numbers from the optics, the obstructed train's
narrower sweep among them, floors the step at exactly half a critical
focus zone of a whole number of steps, takes the focuser's `StepSize`
when the config sets none, reports `mixed` and `configured` for
overrides, and names the missing fact, and on a train whose wheel `rp`
cannot reach refuses the preview of the filter in the path, naming the
train and the wheel, while a named filter is planned all the same;
`focus_train` takes a reference frame, which lists no star, walks the grid all the same,
records no short focus without a prediction and, with a seeded record's
prediction, tries one whose starless reference frame sends it to the
grid as `sparse` before any wing frame, recorded beside the grid's
points with no `grid_centre`,
persists a frame per point, retries once on the same grid — a starless
sweep says nothing about a side — restores the starting position,
records the run with its curve points, its prediction and an attempts
log naming why each attempt failed and what came next, and is
bracketed by `focus_started` and `focus_failed`; a configured
`min_fit_r_squared` leaves that sweep failing on its stars, with no R²
recorded, because a threshold judges a fit and a starless sweep has
none; a filter argument
moves the wheel and an unknown one is refused; a seeded record predicts
the start, a prediction closer than half a critical focus zone is not
moved to, and a stale record is reported, predicts nothing and is reset by
the run, whether its camera or its aperture moved on, while a record
that holds no optics stays fresh and takes the train's on its next
run; a `temperature_sensor` on the simulator's train, whose focuser
has a probe, is refused by `focus_train` and `determine_filter_offsets`
before anything moves, with nothing recorded, and naming one makes a
record stale, which `reset_focus_model` then refuses to take on,
leaving the record as it was; `set_focus_offsets` validates and writes, `reset_focus_model`
drops the history and keeps the offsets, `get_focus_runs` pages newest
first; a cancelled sweep restores the start; a guide-coupled train
pauses and resumes guiding around the sweep, on the failure path too;
a walk stops at the failed step, and a walk with a step whose focuser
its run train does not end in is refused before anything pauses or
moves;
`determine_filter_offsets` tries no short focus even where a seeded
record predicts its sweeps' start, refuses a train without a wheel, a
reference outside its filter list and a `rounds` out of range, and —
every sweep being starless — runs a round and its closing sweep,
records all three, restores the filter it started on and fails naming
how many sweeps did not confirm; and `calibrate_temperature` fits a
seeded record's runs, writes the coefficient `get_focus_model` then reports,
fits runs whose readings span exactly the threshold — in tenths of a
degree, or as an EAF's `f32` widened — reporting that span as the
readings show it, fits only the runs since a `since` cut-off, counting
the earlier ones and keeping the cut-off on the record, refuses a
`since` that names no instant, and refuses a history too short and
one too narrow in temperature, naming each threshold.

`guide_training.feature` runs sweeps through the guide camera. Its
camera is the simulator's camera, a roster camera of `rp`'s like any
other, so the sweep takes the simulator's starless frames. Its guider
is `bdd-infra`'s guider stub, which answers the state reads of the
guider's contract and records every request. `focus_train` and
`determine_filter_offsets` on a guiding train whose focuser the
imaging train has are refused before anything moves, the first by
`rp`'s refocus plan. A `focus_train` sweep through both its attempts
with the guider idle puts the focuser back and sends the guider
nothing but reads, and a `start_guiding` after it goes through: the
run's own lease is released before the call answers. With the guider
reported guiding, the call stops it before the sweep's first move,
sweeps, and after the put-back sends `center_on_target` when the call
carries `center` and then a `start_guiding` with no arguments, in that
order and under the run's lease, on the failure path too, from the
run states `guiding` and `star_lost`. A re-centre `rp` cannot make (it
has no plate solver in the harness) leaves guiding stopped and is named
after the sweep's error, and a guider whose state cannot be read stops
the call before the sweep moves anything. A looping guider is stopped
and not started again. The unit tests pin a cancelled call, which
sends neither, and a start that fails, which fails the call with the
run recorded. A
call that carries `lease_id` sends it on every actuating call and
takes and releases no lease of its own; one without it takes one
lease for the walk's trains and the mount before anything moves, and
a lease another workflow holds refuses the call before anything moves.
The offsets procedure stops a guiding guider once, holds one lease
across every sweep, puts the wheel back, and starts guiding once at
the end.

`auth.feature` spawns only focus-model with `server.tls` and
`server.auth` and proves `/health` and `/mcp` both require the
credential — and that `tools/list` answers with no `rp` running.
`doctor.feature` is the shared doctor smoke.

### Unit Tests

- Config: defaults, the `server` block, CLI overrides, every typed
  bound named on a bad value (an empty or padded `temperature_sensor`
  among them), unknown keys rejected, the default store path per platform.
- Store: round trip, the cap, newest-first reads, the per-filter last
  good, reopen, a newer schema refused, staleness per field — an
  optical fact unknown on either side compared on nothing, an omitted
  obstruction or wavelength compared as a value, the temperature
  sensor compared as written and read as the train's own focuser on a
  record that predates it — the identity filling in on a write, reset,
  a run's confirmation round-tripping and absent on a run that predates
  it.
- Sizing: the worked example, the blur constant from the obstruction
  ratio, the CFZ floor on the step — exact on a zone of whole steps,
  `cfz_steps` reported without residue — a ceiling that absorbs
  floating-point residue and not a millionth of a step, the wavelength
  fallback, the override sources, the missing-fact error.
- Prediction: each term present and absent, the same-filter fallback,
  the half-CFZ and bounds skips, rounding.
- Short focus, over scripted curves: the parabola through three frames
  exact on a hyperbola, the vertex and the slope it gives, each
  fallback — `bounds` before any move, `sparse`, `flat`, `outside`,
  `slope` and `confirmation` — the walk the run then makes on the same
  list, centred on `outside`'s vertex up to one half width out and on
  the start after every other fallback, after an `outside` whose slope
  misses the band, or where the bounds leave the moved grid too few
  positions, the retry a moved grid that fails plans from its own
  centre, a short focus that holds ending the run with its three
  frames,
  a wing a failed move cut short ending it with its account, and
  `calibrate_temperature` fitting short runs about an intercept of
  their own — the slope the two kinds share whatever their
  temperatures, a line through short runs alone, and the span within
  one kind held against the threshold.
- Sweep, over synthetic and recorded curves: the grid and its clamp,
  the star list — the reference frame's filter, the list each frame
  passes on to the next, an empty list's starless walk — the two-star
  gate, the fit and its failure modes — the centre outside the
  samples whatever the R², and `poor_fit` below a configured
  threshold, recorded with its R² and retried on the same grid while
  an R² at the threshold passes — the hyperbola placing focus on
  curves generated across a spread of focal ratios,
  `microns_per_step` values and seeing floors and sized as the
  provider sizes them, the rig's recorded sweeps as the star list
  measures them — rig2's fine and coarse sweeps of 2026-09-08
  and the 2026-09-26 sized ones, each placed where its replay through
  `rp`'s `measure_stars` places it — the confirmation
  verdict and its reason, the 2026-09-26 sizing sweep's confirmation
  frame accepted on its listed stars, the frame kept where it was taken
  and as it measured, through a fallback and a failure after it, the
  fit carried by a failure after it held and by none before, the
  retry centre — the shift onto a monotonic curve's
  extrapolated vertex and its cap, rig2's 2026-11-05 sweeps started off
  focus each centring the next grid on focus, the shift after a sweep
  starved on one side, and each way the samples can fail to agree on a
  side — the
  attempts log of a run that shifted, repeated, ran out of attempts or
  of grid, the wing slope.
- Workflow, against a `mockall` rig: the resolution errors, the
  smallest prediction worth moving to — half a critical focus zone
  rounded up, the configured floor beneath it — the filter
  switch, the sweep plan's refusal of a wheel it cannot read — a
  cancellation staying one — and a named filter's plan reading no
  wheel, the guard on failure and cancellation, the guiding
  handshake and its skips, the record written for each outcome — the
  confirmation on a confirmed run, a fallback and a failure after the
  frame, that failure's run keeping the fit, and the confirmation in
  the model's last run beside the reference — the
  walk — every topology's steps in order, the top-level fields taken
  from the imaging step, the call's `filter` passed only to steps
  through a wheel — its stop-at-failure, and its refusal of a step
  whose focuser its run train does not end in. The temperature source: a
  stand-in read for a focuser without a probe, its reading in the run,
  the last good focus and the record's sensor; refused, with nothing
  moved or recorded, while the train's own focuser reports a
  temperature, and when `rp` does not know the stand-in; no reading
  from a stand-in without a probe or whose read fails, and no stand-in read at all after the train's own read fails;
  the record stale on a named sensor until a reset takes it on, the
  offsets kept; a reset or hand-entered offsets refusing a sensor a
  sweep would refuse, the record left as it was. A sweep through the
  guide camera: `determine_filter_offsets`'s refusal naming every train
  that has its focuser, and none for an imaging train; the stop
  before the first move for every state but `idle`, `paused`,
  `star_lost` and `looping` included, the start again only after a
  run, and a stats read that fails stopping the call before anything
  moves; a walk's pause released by the stop and not resumed; the
  re-centre with the call's `center` and the start with no arguments,
  under the run's lease, on success and failure, neither on a
  cancellation, the start skipped after a failed re-centre, and either
  failure an error after the run is recorded.
- Lease: a caller's `lease_id` on every actuating call of the run and
  no lease taken; without one, one lease for every run train of the
  walk and the mount, taken before the first move with a fresh id and
  released on every path, after the re-centre and the start; a refused
  acquire that moves nothing; a lease that ends mid-run stopping the
  run with its put-back sent again without the id, none after a force
  release, and a put-back another lease refuses named with that
  lease's holder; only `rp`'s
  refusal of this lease read as not held.
- Offsets, against the same rig — the only place a sweep can be made
  to confirm: the median over rounds and its even-split rounding, the
  closing sweep in the walk and in the progress, a focus drifting on
  paused time while the wheel turns and the offsets coming out without
  it, a reference sweep passed over for the nearest confirmed one, a
  filter sweep with a reference on one side only, the drift's rounding
  and a bracket without time, a reference and a filter that never
  confirmed, the argument defaults and refusals, the restore, a subset
  call that keeps what it did not measure, a changed reference that drops what
  it invalidates, and the procedure ending on a device error or a
  put-back that did not land rather than carrying on. On a guiding
  train, one lease across every sweep and the restore, the borrowed
  focuser refused before the first sweep; guiding stopped once before
  the first sweep and started once after the restore.
- Calibration, over a seeded record: the slope and the residual of a
  known line, the runs a fit leaves out and why, two filters put on
  one scale by their offsets, one filter needing none, each refusal
  naming its threshold, a span of exactly the threshold in tenths of a
  degree or in widened `f32` readings fitted and written to the
  thousandth, readings a hair apart spanning nothing under any
  threshold, and a refusal leaving the record untouched.
- Tools: the result shapes and the error text for the argument-level
  refusals.

Only the store's tests open a redb file. Every other unit test holds
its store in memory (`FocusStore::in_memory`): each redb commit flushes its
file, so a test on a file pays a flush per write and runs as slowly as
the disk answers.
