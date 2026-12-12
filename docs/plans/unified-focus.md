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
  reads the median HFD of the guider's frames from its metrics window.
  The provider's `shared: true` walk calls it for a refocus plan's
  `guide` step, and `deep_sky.json` calls it on `guide_focus_degraded`.

The second method exists because PHD2 held the guide camera, so nothing
but PHD2 could expose on it while guiding. The native guider
([guider.md](../services/guider.md)) is an Alpaca client of a guide
camera that its vendor driver serves to `rp` too, and `rp` already
captures through it while the guider is idle
([rp.md § The guide camera guard](https://github.com/rusty-photon/rusty-photon/blob/7812a32fa5a847557eba541b1add49cbd6df78d7/docs/services/rp.md#the-guide-camera-guard)).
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
D7 replaces the order of a guiding train's walk: it sweeps its own
focuser alone.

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
  sweeps, a direct one included. D7 replaces this bullet.
- **A guiding train with no focuser of its own** (rig2's guide path
  behind the FocusLynx) gets its plan's one step, the shared focuser
  swept through the imaging camera. A call on it is no longer refused:
  it focuses the guide path the only way the path can be focused, so a
  client need not know the topology to ask for focus. D7 replaces this
  bullet.
- **A guiding train that shares nothing** (a separate guide scope with
  its own focuser) gets its own focuser swept through the guide camera.

The result's top-level fields (`position`, `hfr`, `temperature_c`, …)
are those of the walk's step run in an imaging train when it has one,
and otherwise of its only step; `steps` lists every sweep with its
`run_train_id`.

### D3 — Before a sweep through the guide camera the provider stops guiding; after it, the provider re-centres and starts guiding again

The provider runs every call of a walk under one train lease, as
[train-leases.md](archive/train-leases.md) defines it
([ADR-030](../decisions/030-a-train-lease-is-a-workflow-s-claim-on-its-trains.md)):
its caller's, when the call carries `lease_id`, or one it takes for the
run on every train the walk reaches, claiming the mount. A sweep through
the guide camera needs the guider idle, because Alpaca gives the camera
one exposure, one image slot and one set of settings for all its
clients, and keeping `rp`'s captures and the guider apart is the lease
holder's job (train-leases.md D11). A pause does not free the camera:
the guider stays `paused`, keeps its lock and, on resume, does not write
again the frame settings the sweep's captures changed. So the provider
stops the run, and afterwards puts the field back and starts a new one,
all under the lease.

`focus_train` takes an optional `center` argument, `{train_id, ra, dec,
duration, tolerance_arcsec, max_attempts}`: the arguments of `rp`'s
[`center_on_target`](../services/rp.md#center_on_target-contract) for
the target the session is on, and an optional `lease_id`, the caller's
lease.

1. Before the first step that captures through the guide camera, with
   `get_guiding_stats` reporting any state but `idle`, the provider
   calls `stop_guiding`, which returns once the guider's exposure has
   ended.
2. It runs the step's sweep under the lease.
3. After the put-back, still under the lease, on a walk that focused
   and on one that failed:
   - with `center`, it calls `center_on_target` with those arguments,
     which removes the drift of the unguided minutes;
   - then it calls `start_guiding` with no arguments. The start writes
     the guider's frame settings, as every start from `idle` does,
     selects fresh guide stars and settles. It uses the calibration the
     guider has stored (a focus move does not invalidate it), and
     calibrates again only while it holds no stored record a run can
     use. A calibration made more than 60° from the celestial equator
     serves only its own run and is not stored
     ([guider.md § Calibration](../services/guider.md#calibration)), so
     a run near the pole that calibrated in-run calibrates again after
     every guide refocus, and one that fails at `calibration.max_steps`
     fails the call.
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
it looks like a success. A guider that was in no run when the call
began is neither re-centred nor started. A lease that ends mid-walk —
the unsafe transition, an operator's release, an `rp` restart — refuses
the provider's next call: it puts back what it can and answers with
the refusal, and the lease's taker decides what runs next
(train-leases.md D7).

The re-centre slews the mount, so `focus_train` is a tool that moves the
mount towards the sky: its registration declares it gated, where it is
`"gate": "none"` today, and `rp`'s safety gate refuses it while
conditions are unsafe and the unsafe transition cancels it in flight
([rp.md § In-Flight Tool Calls](../services/rp.md#in-flight-tool-calls)).
The lease claims the mount, so no other workflow slews or starts
guiding while the walk runs (train-leases.md D8, D11).
The re-centre's slews take the mount motion gate exclusively, as every
slew does: a lease takes no motion gate permit, and keeps other callers'
motion off the mount by refusing it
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
does, keeps it stopped across every sweep of the procedure, all under
one lease, and at the end re-centres, when its call carries `center`,
and starts guiding, under D3's rules for a failure and a cancellation.
It is gated, as `focus_train` is, and takes `lease_id` as it does. The
lease refuses a start of guiding by any other client between two
sweeps. Guiding is off for the whole
procedure, up to half an hour: the operator who runs it mid-night
chooses that.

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
guiding. Each also carries the lease the night or the run holds
(train-leases.md D12), so the walk runs under it.

The document builds `center` from expressions, so the DSL accepts a
`$expr` as a member value of an object written directly as a tool
argument, one level deep; deeper nesting and arrays stay load errors.
Expressions have no object literals, so each call site holds one call
with `center` and one without, under `if params.centering`.

What the rule records follows from which camera measured: when `steps`
holds a step run in an imaging train, it records the result's `hfr` as
`session.last_focus_hfr` and `temperature_c` as
`session.last_focus_temperature`, and resets
`session.frames_since_focus`, as the imaging train's own rules do. A
walk with no such step moved no imaging focuser and records nothing.
D7 replaces this paragraph.

A failed call can leave guiding stopped: the re-centre or the restart
failed, or the call was cancelled after the stop. The Guide Focus Watch
is idle while the guider does not guide, so nothing would fire again,
and the night would image unguided. So the rule's `catch` reads
`get_guiding_stats`, and when `session.guiding` is true and the guider
does not guide, sets `session.reacquire`, as `reacquire-on-guider-stop`
does for a guider that stopped by itself: the next pass acquires the
target again from the slew, and its `start_guiding` ends in a settled
run or, after its three attempts, in a failed session.

### D7 — A guiding train focuses only its own focuser

Settled by the owner on 2026-12-10; it replaces D1's order of a
guiding train's walk, D2's two bullets on guiding trains that share a
focuser with the imaging train, and D6's paragraph on what the guide
refocus records.

A focuser an imaging train holds is that train's to focus: `rp`'s
refocus plan is a train's own terminal focuser alone, captured through
its own camera.

- **A guiding train with a focuser of its own behind a shared one**
  (pier1's `[zwo-eaf, scops-oag, guide camera]`) gets that focuser
  swept through the guide camera, and nothing else. The shared focuser
  is left to the imaging train's own runs, so a guide refocus never
  refocuses the imaging train, and a meridian flip's focus of the
  imaging train followed by a guide refocus put off for the flip sweeps
  the shared focuser once.
- **A guiding train with no focuser of its own** (rig2's guide path
  behind the FocusLynx) has no plan: `get_refocus_plan` refuses it,
  naming the imaging train whose sweep focuses it, and `rp` refuses a
  `guiding.focus_watch` on such a train at load, since nothing could
  answer its `guide_focus_degraded`.
- `deep_sky.json`'s guide refocus records nothing: its walk moves no
  imaging focuser.
- `rp`'s Guide Focus Watch does not re-arm on the imaging train's focus
  of the shared focuser: it keeps its baseline and judges only the
  guide frames measured after that focus. The focus moves the guide
  path by what the imaging camera needs — a filter's offset, a sag
  behind the pick-off, a drift the guide focuser had already taken up
  — and a re-arm would take the guide path it left soft as the new
  reference. Settled by the owner on 2026-12-10, after D7.

## Slices

Each slice follows [development-workflow.md](../skills/development-workflow.md):
design first, BDD second, code third.

| Slice | Description | Status |
|-------|-------------|--------|
| U1 | The design: rp.md (`get_refocus_plan` with capture steps only; `auto_focus`, its config block and its tool row removed; the load refusal; the Guide Focus Watch without its escalation), focus-model.md (`shared` gone and every call a walk, a guiding train without a focuser of its own no longer refused (D2); the stop, re-centre and restart with the `center` argument, `focus_train` gated (D3); `determine_filter_offsets` likewise (D4); the walk's top-level fields; the registration's `requires_tools` and gate map (D5)), session-runner.md (D6), and [rp-focus-curve.md](../crates/rp-focus-curve.md) (one consumer) | Merged 2026-12-03: [U1](https://github.com/rusty-photon/rusty-photon/pull/2020) |
| U2 | `focus-model`: every call walks the plan; the guide step captures through the guide camera, guiding stopped before it, the field re-centred and guiding started after it, all under the run's lease (D1–D4), the lease of [train-leases.md](archive/train-leases.md), so U2 follows its L2; the registration's `requires_tools` and gate map, and `bdd-infra`'s registration, lose `auto_focus` and gain `stop_guiding`, `start_guiding` and `center_on_target`, and their gate maps leave `focus_train` and `determine_filter_offsets` gated (D3, D5). Before a U2 build is installed on a rig, its `plugins[]` entry for focus-model drops the `"none"` gate of those two tools, since the U2 provider is the one that stops guiding and re-centres. Until U3 lands, `deep_sky.json` still sends `shared: true`, so U2's `focus_train` accepts a `shared` argument and ignores it, and U3 removes that acceptance with the document's last `shared` | Merged 2026-12-05: [U2](https://github.com/rusty-photon/rusty-photon/pull/2051) |
| U3 | `session-runner` (with or after train-leases L3, whose lease id every `focus_train` carries): the DSL accepts a `$expr` one level inside an object argument, and catalog validation checks such an object by its literal members; `deep_sky.json`'s `guide-af-on-degraded` calls `focus_train` clear of the meridian flip (`focus_flip_clearance`), and one it puts off runs at the next start of guiding, the flip's or an acquisition's; every `focus_train` passes `center`, `refocus-on-escalation` retires (D6); focus-model's `focus_train` stops accepting `shared` | Merged 2026-12-05: [U3](https://github.com/rusty-photon/rusty-photon/pull/2055) |
| U4 | `rp`: `auto_focus`, the guiding train's `auto_focus` block, the `guide` metric and the watch's escalation retire; the refocus plan's guide-train step names the guide camera (D1, D5). The focus bracket's events carry `train_id`; the Guide Focus Watch holds its baseline through a stop of guiding inside a focus of the guiding train, re-arms on its `focus_complete`, on its cancelled `focus_failed` (the event gains `cancelled`) re-arms, and on any other `focus_failed` keeps the baseline, closes the episode and restarts the cooldown, so a focus still degraded is answered again after the cooldown. Before a U4 build is installed on a rig, its `rp` config drops the guiding train's `auto_focus` block and `focus_watch.escalation_deadline` (both refused at load), the block's `step_size` and `half_width` carried into `focus-model.json`'s `trains.<guide>` where the guiding train's optics leave the provider no derived sweep (not `frames_per_step`: the block's counts guider frames, focus-model's counts captures, so it stays at focus-model's default of 1), and its `plugins[]` entry for focus-model drops `auto_focus` | In progress |
| U5 | On sky: a guide refocus on pier1, the Scops OAG's focuser through the guide camera (D7), guiding stopped, the field re-centred and guiding started again; recorded under [`docs/validation/`](../validation/README.md). It is the guide-focus walk of the native guider's stage G5, run with this plan's method | Not started |

U2 lands after train-leases L2, since its walk spans trains and outlasts today's lease. U2 lands before U3 and U3 before U4, so no build has a night document
calling a tool `rp` no longer serves. U5 needs pier1 at G5.
