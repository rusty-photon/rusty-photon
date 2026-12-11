# Plan: one workflow per train

**Status: COMPLETE (archived 2026-12-11).** Every stage shipped. The plan and [ADR-030](../../decisions/030-a-train-lease-is-a-workflow-s-claim-on-its-trains.md) merged in [#2023](https://github.com/rusty-photon/rusty-photon/pull/2023); the design (L1) in [#2028](https://github.com/rusty-photon/rusty-photon/pull/2028); `rp`'s lease (L2) in [#2032](https://github.com/rusty-photon/rusty-photon/pull/2032) and [#2034](https://github.com/rusty-photon/rusty-photon/pull/2034); `session-runner` (L3) in [#2039](https://github.com/rusty-photon/rusty-photon/pull/2039); `calibrator-flats` and `guide-darks` (L4) in [#2044](https://github.com/rusty-photon/rusty-photon/pull/2044); `polar-align` (L5) in [#2046](https://github.com/rusty-photon/rusty-photon/pull/2046); the guide camera guard's retirement (L6) in [#2064](https://github.com/rusty-photon/rusty-photon/pull/2064); and the rig's records (L7) in [#2079](https://github.com/rusty-photon/rusty-photon/pull/2079) and [#2137](https://github.com/rusty-photon/rusty-photon/pull/2137). L7 closed with a dark build refused under an imaging run's own lease rather than the night schedule's, at the owner's decision ([the record](../../validation/2026-12-11-train-lease-rig2-nights/README.md)). The lease as built is [rp.md § Train Lease](../../services/rp.md#train-lease).

## Goal

A workflow that works with optical trains holds them for as long as it
runs, and no other workflow acts on them meanwhile. At most one
workflow is active on a train at a time. `rp`'s train lease becomes
that claim: a workflow takes one lease for every train it works with,
passes it to every call it makes on them, and gives it back when it
ends. [ADR-030](../../decisions/030-a-train-lease-is-a-workflow-s-claim-on-its-trains.md)
records the decision, which the owner took on 2026-12-02.

The workflows are `session-runner`'s documents (a night of imaging on
the main and the guiding train), `focus-model`'s runs, `calibrator-flats`'
flats, `guide-darks`' builds of the guider's dark library, and
`polar-align`'s alignment. Today they coordinate through `rp` call by
call, and nothing keeps a second workflow off a train between two of a
first's calls:

- **A start of guiding between two darks.** `rp` refuses `start_guiding`
  while one of a dark build's captures holds the guide camera guard, and
  lets it through in the gap between two captures. The guider then
  exposes behind the closed cover and the build ends.
- **Two builds on one train.** Each reads the cover's state before it
  closes it. The second reads it closed, the first reopens it when it
  ends, and the second's remaining darks are lit frames.
- **The dusk document opening the cover in the middle of a dark build,**
  or a test frame, a filter change or a slew landing in the middle of
  any run.

One workflow is protected today: a focus run on the guiding train takes
`rp`'s current train lease
([rp.md § Train Lease](../../services/rp.md#train-lease)). That lease was
made for focus training runs, and its rules show it. It is refused on a
train without a focuser, so a fixed-focus guide scope cannot take one.
It lasts ten minutes at most, ends at the safety transition, holds mount
motion off for its whole length, and makes a call without it wait for it
to end. None of that fits a night, a dark build or a flats run.

## Decisions

Taken by the owner on 2026-12-02, in the order they were asked.

### D1: A lease names trains, and conflicts by device

A lease names the trains its workflow works with. Two leases conflict
when their trains share any device: a camera, a focuser, a filter wheel,
a rotator or a cover calibrator. The flat panel's cover over the main
telescope and the off-axis guider is first in both trains, so flats on
the main train and darks on the guiding train cannot run at once, and
neither can two workflows on trains that share an upstream focuser.

### D2: One lease, a set of trains, all or nothing

A workflow that needs several trains takes one lease that names them
all. `rp` grants it whole or refuses it at once, naming the lease it
conflicts with. A night session takes the main and the guiding train
together, and no workflow ever holds one train while it waits on
another, so leases cannot deadlock. The current lease already reserves
this way: it records everything it will hold before it waits on
anything.

### D3: A provider runs under its caller's lease

Every provider tool that acts on a train takes an optional `lease_id`.
Given one, the provider makes every call of its run under it. Called
without one, the provider takes a lease of its own for its run, and is
refused if another workflow holds the train. So the night document's
`focus_train`, `take_flats` or `build_guide_darks` runs inside the
night's lease, and the same tool called by an operator takes its own.

The id is what makes a call the holder's: whoever presents it acts as
the holder. A caller names its lease's id, as it does today, and a
fresh UUID is the way to name one. Only the taker and the providers it
passes the id to know it: refusals and the listing name a lease by its
holder's label and a handle `rp` gives it, never by its id (D10).

### D4: A call in flight keeps its lease alive

A lease has no fixed duration. While any call under it is in flight it
cannot expire, and the call's own deadline bounds that: a capture's
readout backstop, a move's leg deadlines, a slew's predicted deadline.
An unguided exposure of an hour holds its trains for that hour and its
readout, and no renewal is needed while it runs.

### D5: The idle window is the caller's

Once no call under the lease is in flight, the lease expires after an
idle window unless it is renewed. The caller names the window when it
acquires the lease, within a cap. A call under the lease renews it when
it ends, and `renew_train_lease` renews it without a call. So a
workflow that waits between steps, for dusk or for a target to rise,
keeps its trains, and a workflow that died frees them one window after
its last call ended.

### D6: A call without the lease is refused at once

An actuating call on a device a lease holds, made without that lease's
id, is refused at once, naming the train, the device and the lease that
holds it. It does not wait: a lease can last a night.

- **Reads are always allowed:** every `get_*` tool, image analysis, the
  equipment and image API.
- **Securing calls are always allowed:** what `rp`'s safety transition
  itself does ([rp.md § In-Flight Tool Calls](../../services/rp.md#in-flight-tool-calls)),
  each a move toward the safe state: `abort_slew`, `park`,
  `stop_guiding`, `pause_guiding`, `close_cover`, `calibrator_off`,
  `start_warmup`, and the abort of an exposure. A cover closed or a
  park in the middle of another workflow's frames is a deliberate act,
  as a park is today. `rp`'s safety response is never refused (D7).
- **A train no lease holds is free.** An operator's capture, cover move
  or slew on it runs as today, with no lease.
- **Tools that reach devices without naming a train count too.**
  `start_cooldown` reaches every camera with a setpoint ladder;
  `set_switch`, `power_up`, `power_down`, `connect_device`,
  `disconnect_device` and `restart_service` reach a device's power, its
  session or its driver. Each counts as actuating on every device it
  reaches, and is refused unless it carries the lease that holds them.
  Powering a device off is not securing. An operator who must
  power-cycle a wedged device during a night force-releases the lease
  first (D10).

### D7: A lease ends at the unsafe transition, and its taker takes it again

The overall unsafe transition ends every lease, as it ends the current
one. Acquiring stays allowed while conditions are unsafe. A dark build
whose lease ended re-acquires its train and goes on taking darks, which
`rp` allows while unsafe. A night paused for the weather re-acquires its
trains when it resumes.

- **A re-acquire takes a fresh id:** an id `rp` has seen is refused, as
  today.
- **Only a lease's taker re-acquires it.** A provider running under its
  caller's lease (D3) ends at the refusal of its next call: it puts back
  what it can, unless an operator released the lease, and answers with
  the refusal. The caller, having
  re-acquired its own lease, decides whether to call it again.
- **An `rp` restart is met the same way.** A restart forgets every
  lease, and the next call is refused as never granted by this process.
  The taker re-acquires with a fresh id and goes on, as after the unsafe
  transition. A lease an operator released (D10) is told apart from
  both by the refusal's reason, and ends the workflow.
- **A workflow that resumes after its own restart keeps its id.** A
  restart of the workflow's process leaves its lease live in `rp` until
  its idle window passes. So a workflow that resumes on its own keeps
  the lease's id in the state it resumes from: `session-runner` keeps a
  night's in `night.json`, beside the schedule's place, and a run's own
  lease in the run's record. Resumed, it goes on under that id while the
  lease is live, and re-acquires with a fresh id once it has ended.
- **An operator's release ends the workflow,** which acquires nothing
  again and puts nothing back: the operator holds the devices now. An
  idle end is met as the unsafe transition is: the taker acquires again
  with a fresh id.
- **A refused re-acquire ends the workflow,** which puts back what it
  can. Calls on a train another workflow took in between are refused
  (D6); the workflow leaves that train to its new holder, and its result
  names each device it could not put back and the lease that holds it.

The end does not stop a call in flight: a dark, a bias or a panel flat
runs to its end, as `rp` lets it today
([rp.md § In-Flight Tool Calls](../../services/rp.md#in-flight-tool-calls)).
It refuses the holder's next call until the holder acquires again.
`rp`'s safety response, park, exposure aborts and stopping guiding,
overrides every lease at all times.

### D8: A lease claims the mount when it asks to

The mount belongs to no train, and its motion moves every train's
field. A lease claims it when its acquire asks to, and then holds mount
motion against every other caller: `slew`, `sync_mount`,
`set_tracking`, `unpark`, `center_on_target`, `start_guiding`, `dither`
and `resume_guiding` are refused without the lease. A park is securing,
and never refused (D6). A night, a polar alignment and a
focus run claim the mount. A dark build and a flats run leave it out,
so slews stay free while they run. A claim conflicts with another
lease's claim, as two leases' devices do (D1).

### D9: A lease holds its devices against everyone else

Every lease holds its trains' devices, and drains the cameras behind
them, as the current lease does: no other caller captures through those
cameras, moves those focusers, wheels or rotators, or opens that cover.
Closing it is securing, and passes every lease (D6).
The holder moves any device of its trains under its id. A session
rotates for each target's position angle, and a focus run simply does
not rotate. The current lease's rule that refuses its own holder's moves
of rotators and of a shared upstream focuser retires.

### D10: An operator lists the leases and can force one off

`list_train_leases` shows every live lease: its handle, its trains,
whether it claims the mount, its holder's label, when it was granted,
and its last call. The handle is `rp`'s name for the lease in the
listing and in every refusal; it is not the id, and a call that carries
it acts as nobody's holder. `release_train_lease` releases a lease by
its id, as its holder does, or by its handle, which is the operator's
force release. The holder's next call is refused, naming the release.

### D11: Guiding runs under the lease, and the guide camera guard retires

`start_guiding`, `dither` and `resume_guiding` carry the lease that
holds the guiding train and claims the mount, and `pause_guiding` and
`stop_guiding` need none (D6). The guider uses the guide camera under
the lease. A night session takes one lease for the
main and the guiding train and the mount, and calls `start_guiding`
with it.

The guide camera guard
(formerly in rp.md; [rp.md § The guide camera and the guider's run](../../services/rp.md#the-guide-camera-and-the-guiders-run) states what holds in its place)
retires. It exists so that a start of guiding cannot land in another
workflow's use of the guide camera, and the lease now refuses that
start (D6). Alpaca still gives a camera one exposure, one image slot and
one set of settings for all its clients, so `rp`'s captures through the
guide camera and the guider's run must not overlap. Keeping them apart
is the holder's job: a workflow that captures through the guide camera
while it guides stops guiding first. `rp` reads the guider's state
before no capture, and refuses no capture or start for the camera's
sake. A workflow that captures while its own guiding runs, an operator
who captures through the guide camera on a train no lease holds while
the guider runs, and a guide run that outlived its lease are each the
error of whoever made them, and `rp` does not guard against them.

A refocus of the guiding train stops guiding, captures through the
guide camera, re-centres and starts guiding again, all under its
caller's lease, or a lease the provider takes of its own on every train
the run reaches, claiming the mount
([unified-focus.md](../unified-focus.md) D3 and D4).

### D12: A night holds one lease, dusk to dawn

`session-runner`'s night schedule takes one lease once dusk's wait for
safe conditions ends, just before the power-up: every train its steps
and its runs reach, on a rig all of them, and the mount. A night whose
roof stays shut until dawn takes no lease, so darks and panel flats run
freely meanwhile. Dusk's power-up, camera check, cover and cooldown, every
document the night runs, and dawn's warm-up, cover, park and power-down
all run under it, and the night releases it after dawn's last step. A
dark build or a flats run started while the night holds the rig is
refused. If another workflow holds a train at dusk, the night waits for
its release, trying again until dawn.

A night with no configured run does nothing: it powers nothing, cools
nothing, takes no lease and runs no dawn. An operator who runs a night by hand
powers up, cools and secures the rig with direct calls, which need no
lease on devices no lease holds, and starts each document as a run
outside a night, which takes its own lease. A night whose runs are all refused after its power-up keeps
its lease and secures the rig at dawn. A dawn the night reaches without
a lease, after a roof that stayed shut or a night that ended, takes one
before its steps, waiting for another workflow's release, if one holds
a train, until the next dusk.

A run started outside a night, a document an operator runs, takes a
lease of its own on the trains it works with: its imaging train, and
`rp`'s guiding train when it guides, claiming the mount.

## The lease

```
acquire_train_lease {lease_id, train_ids, claim_mount?, idle?, holder?}
  → {lease_id, handle, trains, devices, cameras, mount, idle, holder}
renew_train_lease {lease_id} → {lease_id, idle}
release_train_lease {lease_id | handle} → {released}
list_train_leases {} → {leases: [{handle, trains, mount, holder, granted_at, last_call_at, in_flight}]}
```

- `train_ids` names one train or more (D2). `devices` lists every device
  of those trains, and `cameras` the trains' cameras followed by the
  other cameras behind a device the lease holds, which it drains (D9).
- `claim_mount` (default `false`) claims the mount (D8).
- `idle` is the idle window (D5): a humantime duration, default `60s`,
  at most `1h`.
- `holder` is a label for messages and the listing, as
  `session-runner night 2026-12-02` or `guide-darks`.
- `handle` is `rp`'s name for the lease in the listing and in every
  refusal, and what an operator's force release names (D10). It does
  not make a call the holder's.
- The id rules of the current lease stand: a caller names the id, an id
  `rp` has seen is refused, and a release that arrives before its
  acquire records the id.

Every actuating tool takes an optional `lease_id` (D6):

| Group | Tools |
|---|---|
| A train's devices | `capture`, `check_camera`, `move_focuser`, `move_rotator`, `set_filter`, `open_cover`, `calibrator_on`, and `auto_focus` until it retires (unified-focus.md D5) |
| The mount (D8) | `slew`, `sync_mount`, `set_tracking`, `unpark`, `center_on_target` (its captures too) |
| Guiding (D11) | `start_guiding`, `dither`, `resume_guiding` |
| Devices reached without a train (D6) | `start_cooldown`, `set_switch`, `power_up`, `power_down`, `connect_device`, `disconnect_device`, `restart_service` |
| Securing, never refused (D6) | `abort_slew`, `park`, `stop_guiding`, `pause_guiding`, `close_cover`, `calibrator_off`, `start_warmup` |

So do the provider tools that act on a train (D3): `focus_train`,
`determine_filter_offsets`, `train_flats`, `take_flats` and
`build_guide_darks`.

A lease ends on release, after its idle window with no call in flight
(D5), at the unsafe transition (D7) and at `rp`'s shutdown. What the
current lease does as it ends stands: it admits no further call, keeps
its slots until its last call has finished, and a release of a lease
with no call in flight gives everything back before it answers. A
force release of a lease with a call in flight answers at once, and the
call's slots come back when it ends. A call whose lease is not held is
refused with `lease '<lease_id>' is not held: <why>`, as today, the why
telling a release, an idle end, the unsafe transition and a restart
apart (D7).

### A night, by example

1. Once dusk's wait for safe conditions ends, `session-runner`'s night
   acquires
   `{lease_id: "<a fresh UUID>", train_ids: ["main", "guide"],
   claim_mount: true, idle: "15m", holder: "session-runner night
   2026-12-02"}`, and keeps the id in `night.json` (D7). The idle window covers
   the longest wait between two of the night's steps.
2. Dusk powers up, checks the cameras, opens the cover and starts the
   cooldown under it. The `deep_sky` document then slews, centres and
   starts guiding with the lease's id. A `build_guide_darks` an operator
   sends meanwhile is refused: it would take a lease on the guiding
   train, which the night holds.
3. A refocus is `focus_train {train_id: "main", lease_id}`: `focus-model`
   runs under the night's lease, stopping and restarting guiding for a
   guide-train step (D11).
4. Clouds: the unsafe transition ends the lease. `rp` parks and stops
   guiding. The night pauses, and acquires again, with a fresh id, when
   conditions are safe.
5. Dawn: `take_flats {train_id: "main", lease_id}`, the warm-up, the
   cover, the park and the power-down, then the release.

### A dark build, by example

1. An operator calls `build_guide_darks {train_id: "guide"}`. With no
   lease given, `guide-darks` acquires `{lease_id: "<a fresh UUID>",
   train_ids: ["guide"], holder: "guide-darks"}`, which leaves the mount
   free.
2. The lease holds the guide camera and the cover, which is first in the
   main train too, so a `start_guiding` or a dusk `open_cover` from
   elsewhere is refused at once, naming `guide-darks`.
3. Conditions turn unsafe: the lease ends, the dark in flight runs to
   its end, and the build's next capture is refused. The lease is its
   own, so it acquires again with a fresh id and goes on (D7).
4. It reopens the cover if it started open, and releases the lease.

## What each service does

- **`rp`:** the lease above in place of the current one, and the `lease_id`
  on every actuating tool. The refusals of D6. The current lease's
  `max_duration`, its ten-minute cap, its focuser rule, its own holder's
  held-still devices, its shared hold on the mount motion gate (D8's
  refusal replaces it), its hold on the guide camera guard and the wait
  of a call without the lease retire. Once every workflow that guides or
  captures through the guide camera takes a lease, the guard retires
  whole (D11).
- **`focus-model`:** every run takes a lease, on any train, not only the
  guiding train's training runs. A run with no `lease_id` takes its own
  lease, claiming the mount; one given a `lease_id` runs under it. The
  sizing of a lease against its ten-minute cap retires. A run never
  takes again a lease that ended: both its tools are gated, so the
  unsafe transition cancels the run with its lease, and a lease lost
  any other way ends the run, which puts back what it can, nothing after
  an operator's release
  ([focus-model.md § The run's lease](../../services/focus-model.md#the-runs-lease)).
- **`session-runner`:** the night's lease, dusk to dawn, around every
  step and run of the night (D12), and a run's own lease for a document
  run outside a night: its imaging train, and the guiding train when it
  guides. It passes the id to every call on those trains, the provider
  tools included, renews it across a long wait, and re-acquires after
  an unsafe spell, an idle end or an `rp` restart (D7). It keeps a night's id in
  `night.json` and a run's own in the run's record, so a night or a run
  it resumes after its own restart goes on under it. A night with no
  configured run no longer powers up or cools (D12): the night
  schedule's power-up step changes to match. A document names the trains
  it works with, never a camera, as `deep_sky` names its `train_id`.
- **`calibrator-flats`:** `train_flats` and `take_flats` take a
  `lease_id`, and take a lease of their own without one, leaving the
  mount free.
- **`guide-darks`:** `build_guide_darks` takes a `lease_id`, and takes a
  lease of its own without one, leaving the mount free. With a lease of
  its own it re-acquires after the unsafe transition and goes on; under
  its caller's it ends there (D7). A start of guiding no longer lands
  between two darks, so the mid-build scenario becomes a refused start.
- **`polar-align`:** a run takes a lease on its train, claiming the
  mount. Its configuration names a train, and `rp` resolves the train's
  camera.

## Other plans

- **[unified-focus.md](../unified-focus.md):** its walk stops guiding
  before a sweep through the guide camera and re-centres and starts
  guiding again after it, all under one lease of this plan: its
  caller's, or one of its own (D3, D11). Its U2 lands after L2. And L6
  needs U2, so that no guiding-train focus run captures without stopping
  guiding once the guard is gone.
- **[native-guider.md](../native-guider.md) G8:** `guide-darks` takes the
  new lease in L4. The rig2 record needs nothing of this plan.
- **[daily-power-cycle.md](../daily-power-cycle.md):** the night schedule's
  power steps reach devices, so they run under the night's lease (D6,
  D12), dawn's power-down among them, before the release. A night with
  no configured run no longer powers up, cools or hands the run slot to
  an operator (D12).

## Stages

Each stage follows
[development-workflow.md](../../skills/development-workflow.md): design
first, BDD second, code third.

| Stage | Work | Status |
|---|---|---|
| **L1** | The design: rp.md (the Train Lease section rewritten; the tool table's `lease_id` and the four lease tools; the guide camera guard's retirement at L6; the capture, cover, focuser, wheel, rotator, mount, guiding, cooling and power sections' refusals), and the provider and orchestrator docs (focus-model.md, session-runner.md, calibrator-flats.md, guide-darks.md, polar-align.md). It records the idle window's default of 60 s and cap of an hour, and that every workflow names trains, `polar-align`'s configuration and the documents included. | Merged 2026-12-03: [stage L1](https://github.com/rusty-photon/rusty-photon/pull/2028) |
| **L2** | `rp`: the new lease and its refusals, the `lease_id` on every actuating tool, renewal and the listing; `focus-model` moved onto it in the same change, since its BDD drives the lease. In two slices. L2a: the lease, its four tools, the refusals of the calls on a train's devices, the mount claim, guiding and `center_on_target`, the securing calls' `lease_id`, and `focus-model`. L2b: the tools that reach devices without naming a train (D6), refused where another lease holds a device they reach. L2a comes first: it replaces the current lease's hold on the motion gate and the guard with the mount claim and the guiding refusal, while the current lease holds no power tool, so nothing it holds goes unheld between the two | Merged 2026-12-04: [stage L2a](https://github.com/rusty-photon/rusty-photon/pull/2032), [stage L2b](https://github.com/rusty-photon/rusty-photon/pull/2034) |
| **L3** | `session-runner`: the night's lease from dusk to dawn, its id in `night.json`, a run's own lease outside a night with its id in the run's record, the id on every call, renewal across waits, re-acquire after an unsafe spell, an idle end or an `rp` restart, and a night with no configured run that powers nothing. A provider call that meets the lease's end inside it is a workflow error the document decides on (D7) | Merged 2026-12-05: [stage L3](https://github.com/rusty-photon/rusty-photon/pull/2039) |
| **L4** | `calibrator-flats` and `guide-darks`: a `lease_id` on their tools, a lease of their own without one, `guide-darks`' re-acquire after the unsafe transition | Merged 2026-12-05: [stage L4](https://github.com/rusty-photon/rusty-photon/pull/2044) |
| **L5** | `polar-align`: a run's lease on its train, claiming the mount, and its configuration naming a train | Merged 2026-12-05: [stage L5](https://github.com/rusty-photon/rusty-photon/pull/2046) |
| **L6** | `rp`: the guide camera guard retires (D11). Until then a capture and a start of guiding still refuse each other through it, and from L2 no lease holds it | Merged 2026-12-06: [stage L6](https://github.com/rusty-photon/rusty-photon/pull/2064) |
| **L7** | On a rig: a night under leases, with a dark build refused while it runs, recorded under [`docs/validation/`](../../validation/README.md) | Merged 2026-12-11. The lease by day on rig2, 2026-12-06: a stand-in for a night's lease held both trains and the mount, and a second workflow's acquire, `calibrator-flats`' `take_flats` and `guide-darks`' `build_guide_darks` were refused naming it, before anything moved ([record](../../validation/2026-12-06-train-lease-rig2-day/README.md), [stage L7, by day](https://github.com/rusty-photon/rusty-photon/pull/2079)). The nights of 2026-12-09 and 2026-12-10 on rig2: the night's lease taken when dusk's wait ended and released after dawn's steps; and on 2026-12-11, during an imaging run's own lease, `build_guide_darks` refused naming it. The owner closed the stage with that refusal under a run's lease, since no night-schedule run was imaging then ([record](../../validation/2026-12-11-train-lease-rig2-nights/README.md)) |

L1 comes first and L2 next. L3, L4 and L5 need L2 and run in any order.
L6 needs L3, L4 and unified-focus.md's U2: the guard keeps protecting
a dark build and a guiding-train focus run until each takes a lease and
stops guiding around its own captures through the guide camera. L7
needs L3.
