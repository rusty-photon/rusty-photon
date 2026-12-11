# ADR-030: A train lease is a workflow's claim on its trains

## Status

Accepted (2026-12-02, by the owner). Supersedes in part
[ADR-026](026-rp-keeps-its-guide-camera-captures-and-the-guider-apart.md):
decisions 2 and 3 whole, the guide camera guard and a lease's step that
takes it. Its decision 1 stands: the guider serves no camera lease. The
plan that carries this decision out is
[`docs/plans/archive/train-leases.md`](../plans/archive/train-leases.md).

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
   caller's lease; without one, the provider takes its own. The id is
   known only to the taker and the providers it passes it to.
4. A lease has no fixed duration. A call in flight under it keeps it
   alive until that call's own deadline.
5. With no call in flight, a lease expires after an idle window its
   caller names at acquire, unless renewed.
6. An actuating call without the lease, on a device the lease holds, is
   refused at once, naming the holder. Reads and securing calls (what
   `rp`'s safety transition itself does: aborts, park, stopping and
   pausing guiding, closing a cover, turning a panel off, a warm-up)
   are always allowed, a train no lease holds is free, and the tools
   that reach devices without naming a train (a cooldown, power, device
   sessions, driver restarts) count as actuating on what they reach.
7. Every lease ends at the unsafe transition, and acquiring stays
   allowed while unsafe. A call in flight runs on as `rp` allows it.
   Only a lease's taker re-acquires it, with a fresh id, after the
   unsafe transition or an `rp` restart; a provider under its caller's
   lease ends instead. A workflow that resumes after its own restart
   keeps its lease's id in the state it resumes from and goes on under
   it.
8. A lease claims the mount only when its acquire asks to.
9. Every lease holds its trains' devices against every other caller and
   drains the cameras behind them. The holder moves any device of its
   trains.
10. An operator lists the live leases, which name each lease by a handle
    and never by its id, and can release any of them by its handle.
11. Guiding runs under the lease that holds the guiding train and claims
    the mount, and the guide camera guard retires. The lease refuses
    every other workflow's start of guiding. A workflow that captures
    through the guide camera while it guides stops guiding first; `rp`
    guards neither that nor a capture on a train no lease holds.
12. A night holds one lease from the end of dusk's wait for safe
    conditions to after dawn's last step, around every step and run of
    the night. A night with no
    configured run does nothing, and an operator who runs one by hand
    does so under a lease of their own.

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
- **A night owns the rig from dusk to dawn.** An operator's dark build
  or flats run is refused while it holds the rig, and one that holds a
  train at dusk makes the night wait for it.
- **A night that pauses for the weather gives its trains up** at the
  unsafe transition and takes them back when it resumes, as it does
  after an `rp` restart. Another workflow can take one in between, and
  the night then ends as on any refusal.
- **The guide camera guard retires,** once every workflow that guides or
  captures through the guide camera takes a lease. Keeping a workflow's
  own captures off the guide camera while it guides is that workflow's
  job, and a mistake there costs that workflow's frames.

## References

- [`docs/plans/archive/train-leases.md`](../plans/archive/train-leases.md): the
  decisions in full, the lease's tools, and the stages.
- [rp.md § Train Lease](../services/rp.md#train-lease): the lease as
  built.
- [rp.md § The guide camera guard](https://github.com/rusty-photon/rusty-photon/blob/7812a32fa5a847557eba541b1add49cbd6df78d7/docs/services/rp.md#the-guide-camera-guard).
