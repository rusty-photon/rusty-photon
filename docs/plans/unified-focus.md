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
no focuser of its own gets no sweep; shared focusers run upstream
first, the guiding train's own focuser last. Only the transport rules,
7 and 8, change: every step captures through `rp`.

### D2 — The provider stops guiding to focus the guide camera, and starts it again

A sweep through the guide camera needs the guider idle, because `rp`'s
guide camera guard admits no capture of `rp`'s while the guider exposes.
A pause does not free the camera: the guider stays `paused`, keeps its
lock and, on resume, does not write again the frame settings the sweep's
captures changed. So the provider stops the run and starts a new one.
This holds for every `focus_train` that sweeps through the guide camera,
with `shared` or without: a call on a guiding train while it guides is
no longer refused at the lease acquire, as a training run is today
([focus-model.md § Training runs on a guiding train](../services/focus-model.md#training-runs-on-a-guiding-train)).
`determine_filter_offsets` keeps that refusal (O2).

1. Before the first step that captures through the guide camera, with
   `get_guiding_stats` reporting a run, the provider calls
   `stop_guiding`, which returns once the guider's exposure has ended.
2. It runs the guiding train's sweep under the train lease, as a
   training run does today.
3. After the put-back and the lease's release, on a run that focused
   and on one that failed, it calls `start_guiding` with no arguments.
   The start writes the guider's frame settings, as every start from
   `idle` does, selects fresh guide stars and settles. It uses the
   calibration the guider has stored (a focus move
   does not invalidate it), and calibrates again only while it holds
   no stored record a run can use. A calibration made more than 60°
   from the celestial equator serves only its own run and is not
   stored ([guider.md § Calibration](../services/guider.md#calibration)),
   so a run near the pole that calibrated in-run, with no stored
   record, calibrates again after every guide refocus, and one that
   fails at `calibration.max_steps` fails the call.
4. A cancelled call does not start guiding: the caller asked the rig to
   stop, and a start is minutes of star selection, perhaps calibration,
   and pulses. It puts back, releases the lease and answers the
   cancellation, the guider left `idle`; the caller's own cleanup
   decides what runs next.

The new selection locks on the stars where they are now, so the field
is off by the drift of the unguided minutes, as after a small dither.
A start that fails is an error on the call, as a failed resume is today
(focus-model.md § Guiding), the sweep's run recorded before it surfaces:
a night must not continue unguided while it looks like a success. A run
that was not guiding when the call began is not started.

The pause the provider takes today around a capture step whose focuser
the guiding train shares (`pause_guiding`, corrections only) stays: the
guide camera keeps exposing there, and only the corrections must not
chase the moving focuser. A walk that pauses for its upstream capture
steps and then stops for its guide-camera step releases the pause by
the stop.

### D3 — `rp`'s `auto_focus` retires

With no caller left, `rp`'s guide-metric `auto_focus` goes, with the
guiding train's `auto_focus` config block and the `guide` metric of the
refocus plan. `rp-focus-curve` keeps its one fit, with the provider as
its only consumer. A guiding train with an `auto_focus` block is refused at load,
naming the train and `focus-model.json`, as an imaging train's block is
today. `focus_train`, proxied by `rp` and bracketed with the focus
events, is the one focus tool on `rp`'s catalog. A rig without the
provider has no focus tool, and says so by its absence.

`rp` refuses to start when a tool a plugin lists in `requires_tools` is
missing from its catalog, and focus-model's registration lists
`auto_focus` today. So the registration loses `auto_focus` (and gains
`stop_guiding` and `start_guiding`) with U2, when the provider stops
calling it, and every rig's `plugins[]` entry and `bdd-infra`'s
registration are edited to match before a build with U4 is installed.

The [Guide Focus Watch](../services/rp.md#guide-focus-watch) stays: it
is a detector, not a sweep. It reads the guider's per-frame HFD and
emits `guide_focus_degraded` and `guide_focus_escalation`; what answers
them changes (D4).

### D4 — The night document calls `focus_train` for every refocus

`deep_sky.json`'s `guide-af-on-degraded` calls `focus_train
{train_id: event.train_id}` where it calls `auto_focus`, and
`refocus-on-escalation` calls `focus_train {train_id: event.train_id,
shared: true}` without reading the plan first. A guiding train with no
focuser of its own is refused by the first, as it is by `auto_focus`
today, and the escalation focuses its shared focuser through the
imaging camera.

What the rules record follows from which camera measured:

- A walk's top-level `hfr` and `temperature_c` are those of its step
  run in an imaging train when it has one, and `steps` lists every
  sweep with its `run_train_id`. The escalation records `hfr` as
  `session.last_focus_hfr` and `temperature_c` as
  `session.last_focus_temperature`, and resets
  `session.frames_since_focus`, only when `steps` holds a step run in
  an imaging train: those baselines belong to the main camera and the
  imaging focuser's probe.
- A walk with no such step, and `guide-af-on-degraded`'s call, moved
  no imaging focuser, and record nothing, as the guide-metric sweep
  records nothing today.

A failed call can leave guiding stopped: the restart failed, or the
call was cancelled after the stop. The Guide Focus Watch is idle while
the guider does not guide, so nothing would escalate, and the night
would image unguided. So both rules' `catch` reads `get_guiding_stats`,
and when `session.guiding` is true and the guider does not guide, sets
`session.reacquire`, as `reacquire-on-guider-stop` does for a guider
that stopped by itself: the next pass acquires the target again from
the slew, which re-centres the field the unguided minutes moved, and
its `start_guiding` ends in a settled run or, after its three
attempts, in a failed session.

## Open items

- **O1 — What `shared` means.** Today `shared: true` decides two things:
  that the call walks the refocus plan, and that the guide step is the
  guide-metric sweep rather than the training run's capture sweep. D1
  removes the second. The flag can stay with the first meaning alone,
  or go, with `focus_train` on a guiding train always walking its plan.
  Walking always is simpler for a client and right for rig2, whose
  guiding train has no focuser of its own; it costs pier1 a sweep of the
  shared EAF through the main camera before every guide refocus, which
  is what the two-tier degraded/escalation pair avoids today.
  Recommendation: keep `shared` as "walk the plan", so the two tiers
  stay.
- **O2 — Whether `determine_filter_offsets` on a guiding train stops
  guiding too.** It is a procedure an operator runs, and today it is
  refused while the guider guides (its lease acquire). Keeping the
  refusal is the recommendation: a procedure that runs for half an hour
  should not take guiding away from a night on its own.

## Slices

Each slice follows [development-workflow.md](../skills/development-workflow.md):
design first, BDD second, code third.

| Slice | Description | Status |
|-------|-------------|--------|
| U1 | The design: rp.md (`get_refocus_plan` with capture steps only; `auto_focus`, its config block and its tool row removed; the load refusal; the Guide Focus Watch's answers), focus-model.md (D2's stop and start, a `focus_train` on a guiding train no longer refused while it guides, the in-session guide step as a capture sweep, the walk's top-level fields (D4), the registration's `requires_tools` gaining `stop_guiding` and `start_guiding` and losing `auto_focus`), session-runner.md (D4's calls, what the rules record and the re-acquisition after a failed call), [rp-focus-curve.md](../crates/rp-focus-curve.md) (one consumer), and O1–O2 settled | Not started |
| U2 | `focus-model`: the guide step captures through the guide camera under the train lease, guiding stopped before it and started after it (D1, D2); the registration's `requires_tools` and `bdd-infra`'s registration lose `auto_focus` and gain `stop_guiding` and `start_guiding` (D3) | Not started |
| U3 | `session-runner`: `deep_sky.json`'s guide-focus rules call `focus_train` (D4) | Not started |
| U4 | `rp`: `auto_focus`, the guiding train's `auto_focus` block and the `guide` metric retire; the refocus plan's guide-train step names the guide camera (D1, D3). Each rig's `plugins[]` entry for focus-model drops `auto_focus` before a U4 build is installed on it | Not started |
| U5 | On sky: a guide refocus on pier1, the EAF through the main camera and the Scops OAG's focuser through the guide camera, guiding stopped and started again; recorded under [`docs/validation/`](../validation/README.md). It is the guide-focus walk of the native guider's stage G5, run with this plan's method | Not started |

U2 lands before U3 and U3 before U4, so no build has a night document
calling a tool `rp` no longer serves. U5 needs pier1 at G5.
