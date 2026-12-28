# pier-cam owns its camera's power

**Status: COMPLETE (archived 2026-12-27).** Every stage shipped, and rig2 runs it. The design (S0) merged in [#2356](https://github.com/rusty-photon/rusty-photon/pull/2356), and the build (S1 and S2) in [#2360](https://github.com/rusty-photon/rusty-photon/pull/2360). rig2 was changed over on 2026-12-26 (S3) and recorded that night from sunset to sunrise: 834 frames, one a minute with none missing, on past the imaging session's own power-down an hour before dawn. The night's first frames were saturated, taken at the setting of the dawn before; [#2379](https://github.com/rusty-photon/rusty-photon/pull/2379) starts each night at the shortest exposure. `doctor --fix --service` ([#2359](https://github.com/rusty-photon/rusty-photon/pull/2359)) came of the change-over's planning. The contract is [`docs/services/pier-cam.md`](../../services/pier-cam.md).

[`pier-cam`](../../services/pier-cam.md) switches its camera on at sunset
and off at sunrise through an Alpaca Switch, connects it, and computes
the Sun's times itself. `rp` holds neither the camera nor its output. The
contract is the design document's; this plan holds the decisions, the
stages and rig2's change-over.

## Decisions

Settled by the owner on 2026-12-24. They replace D2 and D6 of
[the service's first plan](pier-cam.md#decisions).

| # | Question | Decision |
|---|----------|----------|
| O1 | Who powers and connects the camera | `pier-cam`, through the power box's Alpaca Switch and the camera's own driver. `rp`'s roster and power map hold neither |
| O2 | Where the Sun's times come from | `pier-cam` computes them with `rp-ephemeris` from a `site` of its own, so it calls nothing of `rp`'s. The site is configured twice on a rig |
| O3 | What the night is | Sunset to sunrise, the Sun at the horizon, moved by the two offsets. It records every night, with or without a session |
| O4 | Tenet 3 | The configured schedule is a standing decision, as `session-runner`'s is: a start by night switches the output on and a start by day switches it off. It covers the one configured output |

The design adds two choices of its own: an output found off in the middle
of the night is switched on again, and an operator may switch the camera
on by day until the next dawn, or a start by day.

## Stages

| Stage | Work | Status |
|-------|------|--------|
| S0 | The design, the tenet's exception and this plan | Done (#2356) |
| S1 | Sunset and sunrise in `rp-ephemeris`; `pier-cam`'s `site`, its night clock without `rp`, and `mcp_server_url` and `service_auth` gone | Done (#2360) |
| S2 | The camera's keeper: the output, the driver service's restart (the client moves out of `rp` into a shared crate), the connection; `power` in the configuration, the status, the page and the setup page; doctor's client wiring and `joins.pier-cam-shared`; the root README | Done (#2360) |
| S3 | rig2 changed over, and one night recorded from sunset to sunrise | Done: changed over on 2026-12-26, the night recorded whole ([rig2](#rig2)) |

S1 and S2 reach `main` as one pull request. S1 alone would record from
sunset a camera that `rp` still powers at civil dusk, and would change
the configuration file twice.

## rig2

`pier-cam` refuses a configuration with a key it does not know and one
without `site`, so the build that carries S1 and S2 does not start on the
file rig2 had. rig2's updater runs each configured service's `doctor` from
the new build on that service's file before it installs, and installs
nothing when one is refused, so the files had to change before the
install, not after it. The running services read their files only at a
start, so by day the change waited for the install to restart them.

On 2026-12-26 and the morning after, at the rig's time (CST):

1. **10:50.** Both files changed together: with `rp` still holding the
   output, its `power_down` would cut the camera when a session ends. From
   `rp.json` went the `asi662mc` roster entry and the `ASI662 Piercam`
   output of the `upbv2` power map. Into `pier-cam.json` came `site` (as
   `rp`'s) and `power` (`upbv2-driver`, output `ASI662 Piercam`), and out
   of it went `mcp_server_url` and `service_auth`. The updater's dry run
   passed on the result.
2. **16:03.** The nightly of `756b386d` was installed. `pier-cam` read
   `day`, its output off and its camera disconnected.
3. **17:41, sunset.** The output went on, `zwo-camera` restarted once and
   served the camera rather than a placeholder, and recording began 38 s
   after the switch.
4. **06:37, 2026-12-27.** The session cut its own outputs. The pier camera's stayed on
   and the frames went on.
5. **07:35, sunrise.** The camera was disconnected and the output switched
   off within a second, and the video was made in about a minute.
