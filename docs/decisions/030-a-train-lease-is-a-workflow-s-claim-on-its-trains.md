# ADR-030: A train lease is a workflow's claim on its trains

## Status

Accepted (2026-12-02, by the owner). Supersedes in part
[ADR-026](026-rp-keeps-its-guide-camera-captures-and-the-guider-apart.md):
in decision 2, the guiding train's train lease as a holder of the guide
camera guard; and decision 3 whole. The rest of ADR-026 stands. The
plan that carries this decision out is
[`docs/plans/train-leases.md`](../plans/train-leases.md).

## Context

Several workflows act on the optical trains through `rp`:
`session-runner`'s documents, `focus-model`'s runs, `calibrator-flats`'
flats, `guide-darks`' builds of the guider's dark library and
`polar-align`'s alignment. `rp` keeps them apart one call at a time: a
camera has a capture slot, a device a slot of its own, the mount a
motion gate, the guide camera a guard. Between two calls of one
workflow, nothing keeps another off the train. A start of guiding lands
between two darks, two builds on one train undo each other's cover
moves, and the dusk document opens a cover in the middle of a dark
build.

`rp`'s train lease, as built, protects one workflow: a focus run on a
train with a focuser, for at most ten minutes, ending at the safety
transition, holding mount motion off for its whole length, and holding
the guide camera guard so that no guiding starts while it lasts. Its
rules come from a focus run's needs, and none of them fits a night of
imaging, a dark build or a flats run.

## Decision

**A train lease is a workflow's claim on the trains it works with. At
most one workflow holds a train at a time.**

1. A lease names trains, and two leases conflict when their trains share
   a device.
2. One lease names every train its workflow needs, granted all or
   nothing.
3. A provider tool takes an optional `lease_id` and runs under its
   caller's lease; without one, the provider takes its own.
4. A lease has no fixed duration. A call in flight under it keeps it
   alive until that call's own deadline.
5. With no call in flight, a lease expires after an idle window its
   caller names at acquire, unless renewed.
6. An actuating call without the lease, on a device the lease holds, is
   refused at once, naming the holder. Reads and stop-class commands are
   always allowed, a train no lease holds is free, and the tools that
   reach devices without naming a train (coolers, power, device
   sessions, driver restarts) count as actuating on what they reach.
7. Every lease ends at the unsafe transition, and acquiring stays
   allowed while unsafe. A call in flight runs on as `rp` allows it.
8. A lease claims the mount only when its acquire asks to.
9. Every lease holds its trains' devices against every other caller and
   drains the cameras behind them. The holder moves any device of its
   trains.
10. An operator lists the live leases and can release any of them.
11. Guiding runs under the lease that holds the guiding train and claims
    the mount. The guide camera guard keeps the holder's own captures
    and the guider's run apart, call by call, and no lease holds it for
    its whole life.

## Consequences

- **`rp`:** the lease is redefined. `acquire_train_lease` takes a set of
  trains, a mount claim, an idle window and a holder's label;
  `renew_train_lease` and `list_train_leases` join it. Every actuating
  tool takes a `lease_id`. The current lease's ten-minute cap, its
  focuser rule, its holder's held-still devices and the wait of a call
  without the lease retire.
- **Every workflow takes a lease** for its run, or runs under its
  caller's: `session-runner`, `focus-model`, `calibrator-flats`,
  `guide-darks` and `polar-align`.
- **An operator's call on a held train is refused.** Recovering a wedged
  device during a night means releasing the night's lease first, and the
  night learns of it at its next call.
- **A night that pauses for the weather gives its trains up** at the
  unsafe transition and takes them back when it resumes. Another
  workflow can take one in between, and the night then ends as on any
  refusal.
- **The guide camera guard keeps one job:** captures and the guider's
  run never overlap on the camera.

## References

- [`docs/plans/train-leases.md`](../plans/train-leases.md): the
  decisions in full, the lease's tools, and the stages.
- [rp.md § Train Lease](../services/rp.md#train-lease): the lease as
  built.
- [rp.md § The guide camera guard](../services/rp.md#the-guide-camera-guard).
