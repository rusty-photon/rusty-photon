# Plan: one way to focus every train

## Goal

A client asks for focus in one way, for any train: `focus_train
{train_id}` on `rp`'s catalog, served by the
[`focus-model`](../services/focus-model.md) provider. Every sweep, the
guiding train's included, is a capture sweep: frames taken through the
train's camera with `rp`'s `capture`, stars measured with
`measure_stars`, the curve fitted by the provider.
[#1984](https://github.com/rusty-photon/rusty-photon/issues/1984)
records the owner's intent; this plan is its design.

Two methods focus a train today:

- **An imaging train**, and a guiding train's training run, by the
  provider's capture sweep (`focus_train`).
- **A guiding train in session**, by `rp`'s guide-metric `auto_focus`:
  it moves the guiding train's own focuser while the guider guides and
  reads the median HFD of the guider's frames from its metrics window
  ([rp.md § `auto_focus` Contract](../services/rp.md#auto_focus-contract)).
  The provider's `shared: true` walk calls it for a refocus plan's
  `guide` step, and `deep_sky.json` calls it on `guide_focus_degraded`.

The second method exists because PHD2 held the guide camera, so nothing
but PHD2 could expose on it while guiding. The native guider
([guider.md](../services/guider.md)) is an Alpaca client of a guide
camera that its vendor driver serves to `rp` too, and `rp` already
captures through it while the guider is idle
([rp.md § The guide camera guard](../services/rp.md#the-guide-camera-guard)).
The provider's training run on a guiding train does exactly that. What
the guide-metric sweep still offers is focus without stopping guiding,
and that costs more than it saves:

- It moves the guide focuser under a guider that is correcting on the
  stars it is defocusing, so the corrections of the sweep's frames are
  noisy and a star can be lost.
- It has none of the provider's knowledge: no predicted start, no
  sweep sized from the optics, no retries, no record of past runs, no
  filter offsets or temperature term.
- It is a second fit, a second sweep geometry (the guiding train's
  `auto_focus` block) and a second put-back rule to keep in step with
  the provider's.

The [native guider study](native-guider.md) § 8 left open whether the
second mechanism is still needed once the guide camera is an ordinary
Alpaca camera. This plan settles it: it is not.

## Decisions

Settled by the owner on 2026-12-01.

### D1 — Every sweep is a capture sweep

The provider focuses every train through the train's camera, the
guiding train in session included. `rp`'s refocus plan
([`get_refocus_plan`](../services/rp.md#get_refocus_plan-contract))
lists capture steps only: the guiding train's own focuser is a capture
step run in the guiding train with the guide camera, where it is a
`guide` step with a `null` camera today.

The topology rules stay as they are
([focus-model plan](archive/focus-model.md) O4, rules 1–6): a focuser
an imaging train holds is focused only through an imaging train's
camera, the guide camera taken as parfocal with it; a guide path with
no focuser of its own gets no sweep of its own; shared focusers run
upstream first, the guiding train's own focuser last. Only the
transport rules, 7 and 8, change: every step captures through `rp`.

### D2 — `focus_train` always walks the train's refocus plan, and `shared` goes

`focus_train {train_id}` walks `get_refocus_plan` for the train it is
given, whatever the train: each step a capture sweep of that step's
focuser through its run train's camera, recorded on the run train's
record. The `shared` argument retires, and with it the line between a
training run and in-session focus that it drew.

- **An imaging train's** plan is its own focuser, since an imaging
  train holds at most one (rp.md § Optical Trains). Nothing changes
  for it.
- **A guiding train with a focuser of its own** that shares an upstream
  focuser with the imaging train (pier1's `[zwo-eaf, scops-oag, guide
  camera]`) gets the shared focuser swept through the main camera, then
  its own through the guide camera. Every call on it pays for both
  sweeps, a direct one included.
- **A guiding train with no focuser of its own** (rig2's guide path
  behind the FocusLynx) gets its plan's one step, the shared focuser
  swept through the imaging camera. A call on it is no longer refused:
  it focuses the guide path the only way the path can be focused, so a
  client need not know the topology to ask for focus.
- **A guiding train that shares nothing** (a separate guide scope with
  its own focuser) gets its own focuser swept through the guide camera.

The result's top-level fields (`position`, `hfr`, `temperature_c`, …)
are those of the walk's step run in an imaging train when it has one,
and otherwise of its only step; `steps` lists every sweep with its
`run_train_id`.

### D3 — Before a sweep through the guide camera the provider stops guiding; after it, the provider re-centres and starts guiding again

A sweep through the guide camera needs the guider idle. Alpaca gives a
camera one exposure, one image slot and one set of settings for all its
clients, so `rp`'s captures through the guide camera and the guider's
run must not overlap, and keeping them apart is the lease holder's job
([train-leases.md](train-leases.md) D11). Until `rp`'s guide camera
guard retires (train-leases.md stage L6), `rp` also refuses a capture
through the guide camera while the guider exposes. A pause does not
free the camera: the guider stays `paused`, keeps its lock and, on
resume, does not write again the frame settings the sweep's captures
changed. So the provider stops the run, and afterwards puts the field
back and starts a new one. The train lease reads no guider, so a call
on a guiding train while it guides meets no refusal at the acquire: the
stop, not the lease, keeps the guider off the camera
([focus-model.md § Training runs on a guiding train](../services/focus-model.md#training-runs-on-a-guiding-train)).

The whole walk runs under one train lease: its caller's, when the call
carries a `lease_id`, and otherwise the provider's own, which names
every train the walk reaches and claims the mount
([focus-model.md § The train lease](../services/focus-model.md#the-train-lease)).
The stop is a securing call and passes every lease. The sweep, the
put-back, the re-centre and the start carry the lease's id, and the
provider releases a lease of its own only after the start, so no other
workflow takes the train or the mount between the sweep and the start.

`focus_train` takes an optional `center` argument, `{train_id, ra, dec,
duration, tolerance_arcsec, max_attempts}`: the arguments of `rp`'s
[`center_on_target`](../services/rp.md#center_on_target-contract) for
the target the session is on.

1. Before the first step that captures through the guide camera, with
   `get_guiding_stats` reporting a run, the provider calls
   `stop_guiding`, which returns once the guider's exposure has ended.
2. It runs the step's sweep under the lease.
3. After the put-back, still under the lease, on a walk that focused
   and on one that failed:
   - with `center`, it calls `center_on_target` with those arguments
     and the lease's id, which removes the drift of the unguided
     minutes;
   - then it calls `start_guiding` with no arguments but the lease's
     id. The start writes the guider's frame settings, as every start
     from `idle` does, selects fresh guide stars and settles. It uses the
     calibration the guider has stored (a focus move does not invalidate
     it), and calibrates again only while it holds no stored record a
     run can use. A calibration made more than 60° from the celestial equator
     serves only its own run and is not stored
     ([guider.md § Calibration](../services/guider.md#calibration)), so
     a run near the pole that calibrated in-run calibrates again after
     every guide refocus, and one that fails at `calibration.max_steps`
     fails the call.

   Then it releases a lease of its own; a caller's stays held.
4. A cancelled call neither re-centres nor starts guiding: the caller
   asked the rig to stop, and both are minutes of slews, frames and
   pulses. It puts back, releases a lease of its own and answers the
   cancellation, the guider left `idle`; the caller's own cleanup
   decides what runs next.

Without `center` the provider starts guiding where the mount points,
and the field is off by the drift, as after a small dither: an
operator's direct call that names no target gets that. A re-centre or a
start that fails is an error on the call, as a failed resume is today
(focus-model.md § Guiding), the sweep's run recorded before it
surfaces: a night must not continue unguided, or off its target, while
it looks like a success. A run that was not guiding when the call began
is neither re-centred nor started.

The re-centre slews the mount, so `focus_train` is a tool that moves the
mount towards the sky: its registration declares it gated, where it is
`"gate": "none"` today, and `rp`'s safety gate refuses it while
conditions are unsafe and the unsafe transition cancels it in flight
([rp.md § In-Flight Tool Calls](../services/rp.md#in-flight-tool-calls)).
The re-centre runs under the lease, and its slews take the mount motion
gate exclusively, as every slew does: a lease takes no motion gate
permit, and keeps other callers' motion off the mount by refusing it
([rp.md § Train Lease](../services/rp.md#train-lease)).

The pause the provider takes today around a capture step whose focuser
the guiding train shares (`pause_guiding`, corrections only) stays: the
guide camera keeps exposing there, and only the corrections must not
chase the moving focuser. A walk that pauses for its upstream capture
steps and then stops for its guide-camera step releases the pause by
the stop.

### D4 — `determine_filter_offsets` stops guiding too

On a guiding train whose sweeps run through the guide camera,
`determine_filter_offsets` stops guiding before its first sweep, as D3
does, keeps it stopped across every sweep of the procedure, and at the
end re-centres, when its call carries `center`, and starts guiding,
under D3's rules for a failure and a cancellation. Every sweep, the
restore, the re-centre and the start run under one lease, its caller's
or its own, as D3's walk does. It is gated, as
`focus_train` is.

The lease holds the guiding train for the whole procedure, so `rp`
refuses every other caller's start of guiding between two sweeps
([train-leases.md](train-leases.md) D11). The lease reads no guider,
and the procedure does not rely on it to. Until `rp`'s guide camera
guard retires (train-leases.md stage L6), a start sent to the guider by
a client other than `rp` fails the
next capture through the guide camera, and the procedure ends with the
rig put back; from L6 such a start is that client's error, as
train-leases.md D11 has it. Guiding is off for the whole procedure, up
to half an hour: the operator who runs it mid-night chooses that.

### D5 — `rp`'s `auto_focus` retires, and the guide focus watch keeps one event

With no caller left, `rp`'s guide-metric `auto_focus` goes, with the
guiding train's `auto_focus` config block and the `guide` metric of the
refocus plan. `rp-focus-curve` keeps its one fit, with the provider as
its only consumer. A guiding train with an `auto_focus` block is
refused at load, naming the train and `focus-model.json`, as an imaging
train's block is today. `focus_train`, proxied by `rp` and bracketed
with the focus events, is the one focus tool on `rp`'s catalog. A rig
without the provider has no focus tool, and says so by its absence.

`rp` refuses to start when a tool a plugin lists in `requires_tools` is
missing from its catalog, and focus-model's registration lists
`auto_focus` today. So the registration loses `auto_focus` (and gains
`stop_guiding`, `start_guiding` and `center_on_target`) with U2, when
the provider stops calling it, and every rig's `plugins[]` entry and
`bdd-infra`'s registration are edited to match before a build with U4
is installed.

The [Guide Focus Watch](../services/rp.md#guide-focus-watch) stays a
detector: it reads the guider's per-frame HFD and emits
`guide_focus_degraded`. Its second event, `guide_focus_escalation`, and
the `escalation_deadline` behind it retire: the escalation is the
second tier of a two-tier answer, a guide-only sweep first and the full
walk if the trend persists, and with every call walking the plan (D2)
the first answer is the full walk.

### D6 — The night document answers a degrading guide focus with one `focus_train`

`deep_sky.json`'s `guide-af-on-degraded` calls `focus_train {train_id:
event.train_id}` where it calls `auto_focus`, and `refocus-on-escalation`
retires with its event. Every `focus_train` the document makes — the
per-target focus, the frames-since-focus, HFR-degradation and
temperature rules, and this one — passes `center` with the target and
the centering parameters it passes `center_on_target`, when
`params.centering` is true; the provider uses it only when it stopped
guiding.

What the rule records follows from which camera measured: when `steps`
holds a step run in an imaging train, it records the result's `hfr` as
`session.last_focus_hfr` and `temperature_c` as
`session.last_focus_temperature`, and resets
`session.frames_since_focus`, as the imaging train's own rules do. A
walk with no such step moved no imaging focuser and records nothing.

A failed call can leave guiding stopped: the re-centre or the restart
failed, or the call was cancelled after the stop. The Guide Focus Watch
is idle while the guider does not guide, so nothing would fire again,
and the night would image unguided. So the rule's `catch` reads
`get_guiding_stats`, and when `session.guiding` is true and the guider
does not guide, sets `session.reacquire`, as `reacquire-on-guider-stop`
does for a guider that stopped by itself: the next pass acquires the
target again from the slew, and its `start_guiding` ends in a settled
run or, after its three attempts, in a failed session.

## Slices

Each slice follows [development-workflow.md](../skills/development-workflow.md):
design first, BDD second, code third.

| Slice | Description | Status |
|-------|-------------|--------|
| U1 | The design: rp.md (`get_refocus_plan` with capture steps only; `auto_focus`, its config block and its tool row removed; the load refusal; the Guide Focus Watch without its escalation), focus-model.md (`shared` gone and every call a walk, a guiding train without a focuser of its own no longer refused (D2); the stop, re-centre and restart with the `center` argument, `focus_train` gated (D3); `determine_filter_offsets` likewise (D4); the walk's top-level fields; the registration's `requires_tools` and gate map (D5)), session-runner.md (D6), and [rp-focus-curve.md](../crates/rp-focus-curve.md) (one consumer) | Not started |
| U2 | `focus-model`: every call walks the plan; the guide step captures through the guide camera, guiding stopped before it, the field re-centred and guiding started after it, all under one train lease, the caller's or the provider's own ([train-leases.md](train-leases.md) D11) (D1–D4); the registration's `requires_tools` and gate map, and `bdd-infra`'s registration, lose `auto_focus` and gain `stop_guiding`, `start_guiding` and `center_on_target` (D5) | Not started |
| U3 | `session-runner`: `deep_sky.json`'s `guide-af-on-degraded` calls `focus_train`, every `focus_train` passes `center`, `refocus-on-escalation` retires (D6) | Not started |
| U4 | `rp`: `auto_focus`, the guiding train's `auto_focus` block, the `guide` metric and the watch's escalation retire; the refocus plan's guide-train step names the guide camera (D1, D5). Each rig's `plugins[]` entry for focus-model drops `auto_focus` before a U4 build is installed on it | Not started |
| U5 | On sky: a guide refocus on pier1, the EAF through the main camera and the Scops OAG's focuser through the guide camera, guiding stopped, the field re-centred and guiding started again; recorded under [`docs/validation/`](../validation/README.md). It is the guide-focus walk of the native guider's stage G5, run with this plan's method | Not started |

U2 needs [train-leases.md](train-leases.md)'s L2, whose lease its
re-centre and start carry. U2 lands before U3 and U3 before U4, so no build has a night document
calling a tool `rp` no longer serves. U5 needs pier1 at G5.
