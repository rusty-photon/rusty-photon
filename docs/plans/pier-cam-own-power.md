# pier-cam owns its camera's power

[`pier-cam`](../services/pier-cam.md) switches its camera on at sunset
and off at sunrise through an Alpaca Switch, connects it, and computes
the Sun's times itself. `rp` holds neither the camera nor its output. The
contract is the design document's; this plan holds the decisions, the
stages and rig2's change-over.

## Decisions

Settled by the owner on 2026-12-24. They replace D2 and D6 of
[the service's first plan](archive/pier-cam.md#decisions).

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
| S1 | Sunset and sunrise in `rp-ephemeris`; `pier-cam`'s `site`, its night clock without `rp`, and `mcp_server_url` and `service_auth` gone | In review |
| S2 | The camera's keeper: the output, the driver service's restart (the client moves out of `rp` into a shared crate), the connection; `power` in the configuration, the status, the page and the setup page; doctor's client wiring and `joins.pier-cam-shared`; the root README | In review |
| S3 | rig2 changed over, and one night recorded from sunset to sunrise | Not started |

S1 and S2 reach `main` as one pull request. S1 alone would record from
sunset a camera that `rp` still powers at civil dusk, and would change
the configuration file twice.

## rig2

`pier-cam` refuses a configuration with a key it does not know and one
without `site`, so the build that carries S1 and S2 does not start on
rig2's present file, and rig2 installs each nightly by itself. The files
change by day, between that install and sunset:

1. `rp.json`: the `asi662mc` roster entry and the `ASI662 Piercam` output
   of the `upbv2` power map go, and `rp` restarts.
2. `pier-cam.json`: `site` (as `rp`'s) and `power` (`upbv2-driver`,
   output `ASI662 Piercam`) come; `mcp_server_url` and `service_auth` go,
   by hand or by `doctor --fix`, which deletes them beside a `site` and
   wires `power.auth`; `pier-cam` restarts, and switches the output off,
   since it is day.
3. After sunset: the output reads on, `zwo-camera` serves the camera
   rather than a placeholder, and frames arrive. After the next sunrise:
   the camera reads disconnected, the output off, and the video is made.

Both files change together: with `rp` still holding the output, its
`power_down` cuts the camera when a session ends.
