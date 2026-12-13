# calibrator-flats -- Flat-Field Tool Provider

## Overview

`calibrator-flats` is a tool provider ([rp.md § Plugin-Provided
Tools](rp.md#plugin-provided-tools)) that owns one thing neither `rp`
nor a `session-runner` document can hold: **the exposure time and panel
brightness that produce a 50 % flat for each optical train and filter**,
learned once at dusk and reused every night after. It serves three tools
through `rp`'s catalog — `train_flats`, `take_flats`,
`get_flat_training` — backed by a [redb](https://crates.io/crates/redb)
store keyed by train and filter, and drives the rig by calling `rp`'s
own primitive tools as an MCP client. A night document takes flats with
one `take_flats` call, a `train_id` and its night's
[train lease](#the-train-lease).

The service has no run surface of its own: MCP is the only way in, and
`/health` serves systemd, sentinel and `doctor`.

### Tenets

1. **Target 50 % well depth.** A flat's median should sit at half the
   camera's `max_adu`. The fraction is fixed — it is not a config field
   and it is not stored.
2. **Train once, take every night.** `train_flats` runs the proportional
   exposure search per filter and writes a record when it converges;
   `take_flats` reads the record and captures at exactly that duration
   and brightness. Nothing is re-derived on a night that is only taking
   flats.
3. **A stale record is untrained.** A record whose `camera_id`,
   `max_adu`, `gain`, `offset` or `readout_mode` no longer match what
   `rp` reports for the train's camera is refused, naming the filter and
   the field that changed. A flat taken in another readout mode does not
   calibrate a frame, and a mode can change the sensor's response, so
   the duration a search found in one mode does not carry to another.
   Age alone is not a criterion, and neither is the binning: the
   provider names the binning of every frame it takes, so the record's
   binning is the one its flats are taken at ([Binning](#binning)).
4. **A bad request actuates nothing.** `take_flats` checks every
   requested filter against the store *before* touching the cover, the
   panel or the wheel. The first thing a refused call moves is nothing.
5. **Put things back.** A cover that was open when a tool started is
   reopened at the end; one that was closed — or read as `Moving`,
   `Unknown` or `Error` — stays closed, because covered is the state
   that protects the optics. The panel is always turned off. Cleanup
   runs on every exit: success, error and cancellation alike.
6. **Verification is advisory.** Every flat is measured after the fact
   and a median outside the tolerance band is a warning in the result,
   never a retry and never a failure: a dying lamp, a powered-off panel,
   an aged panel and a wrong filter in the drawer all look the same from
   here, and the operator decides whether to retrain.
7. **No actuation at startup.** The provider answers `tools/list` with
   no `rp` in sight and connects to `rp` lazily, per tool call. Nothing
   moves until a client asks for flats.

## Architecture

`calibrator-flats` is both an MCP **server** (`/mcp`, registered in
`rp` as a `type: "tool_provider"` plugin) and an MCP **client** of `rp`
(the standard `rp-mcp-client`).
A client of `rp` — a `session-runner` document, an operator's MCP
client — calls `take_flats` on `rp`; `rp` proxies the call here; the
tool body connects back to `rp` and drives the cover, panel, wheel and
camera through `rp`'s primitives; the result goes back through `rp`
verbatim, with progress relayed and cancellation forwarded.

```
  session-runner / operator        rp (equipment gateway)          calibrator-flats (tool provider)
  ┌───────────────────┐            ┌───────────────────────┐        ┌────────────────────────────┐
  │ tools/call        ├───────────►│ proxy: take_flats     ├───────►│ /mcp  take_flats           │
  │  take_flats       │            │  (gate: none)         │        │  ├─ FlatStore (redb)       │
  │  {train_id, count}│◄───────────┤ progress + result     │◄───────┤  └─ McpClient ─┐           │
  └───────────────────┘            │                       │        └───────────────┼────────────┘
                                   │ get_train_info        │◄───────────────────────┘
                                   │ get_camera_info       │   set_filter, capture, compute_image_stats,
                                   │ close_cover, open_cover, calibrator_on, calibrator_off, get_cover_state
                                   │ acquire_train_lease, renew_train_lease, release_train_lease
                                   └───────────────────────┘
```

There is no cycle at startup: `rp` dials the provider once to discover
its tools, and the provider does not need `rp` to answer `tools/list`.
`rp`'s packaged unit orders itself `After=` this one so a cold boot
finds the provider up before `rp` dials it.

### Port

11170 (configurable). `/mcp` and `/health` share the `server` block —
the same `server.tls` and `server.auth` guard both, so `rp`'s
registration `auth` is the same observatory credential every other
first-party client presents.

### Transport

Stateless streamable HTTP with JSON responses (`legacy_session_mode =
false`, `json_response = true`), the stack `rp` itself serves. The
`Host` allowlist is rmcp's loopback defaults plus the machine's hostname,
the authority of `server.advertised_url` when it is set (its port
included when the URL names one), the explicit bind address, and every
non-loopback interface address on a wildcard bind — the same derivation
`rp` uses ([rp.md § MCP Server](rp.md#mcp-server)), so `rp` can dial the
provider by hostname, by LAN address or by the public name an ACME
install gives it, not only through `localhost`. A request addressed to
any other authority is answered `403 Forbidden`.

On an ACME install `rp` dials `https://calibrator-flats.<domain>:11170/mcp`,
the name the wildcard certificate covers, and doctor writes that URL
into `server.advertised_url` ([doctor.md § ACME
convergence](doctor.md#acme-convergence)). Without it the provider
refuses `rp`'s requests, and `rp`, which dials every provider at
startup, does not start.

## Tools

All three tools are registered ungated (`"gate": "none"`) in `rp`'s
config. Flats are what an unsafe hour is for: the cover is closed and the
roof can be too. The optics only get exposed through `open_cover`, which
`rp` gates on its own, so the safety property holds by composition — see
[Cleanup](#cleanup-and-cancellation) for what a refused reopen looks
like. Nothing in the provider reads safety state.

Every `capture` the provider makes — the [exposure
search](#exposure-search)'s probe exposures and the flats themselves —
names `light_source: "panel"`: the provider drives a cover
calibrator, whose panel moves with the optics. That is what lets `rp`
take it while conditions are unsafe, and lets one in flight run on
through the unsafe transition: `rp` refuses, and cancels in flight, a
capture that names no light source as a frame that needs the sky
(`rp.md` § Capture Tool Details, *Light source*). The flats also carry
`frame_type: "Flat"`; a probe
carries no frame type, so it stays a plain, unfiled capture.

Every tool takes a `train_id`. The provider resolves the train through
`rp`'s `get_train_info` — the terminal camera, the sole filter wheel
with its filter names, the cover calibrator — and never carries a
per-train filter list of its own. A train without a cover calibrator, or
without a camera, is a tool error naming the train before anything
moves.

### Filter selection

A `filters` argument names wheel positions by their configured names.
On a train with a filter wheel, `filters` defaults to every name the
wheel reports, in position order; a name the wheel does not have is an
error naming it and listing what the wheel has. On a filterless train
(a one-shot-color camera), `filters` must be absent — passing it is an
error — and the single capture group stores under the train id alone.

### Binning

Every `capture` the provider makes names its `binning`. A probe names
the binning `train_flats` trains at: `"1x1"`, or what its `binning`
argument names. A flat names the binning of its filter's record, which
is the binning that record's search captured at, so `take_flats` takes
its flats at the binning their duration was learned at.

A train and filter hold one record, so a retrain at another binning
replaces a filter's record, and a filter the retrain did not converge
keeps the record at the binning it had. Flats must match the binning of
the lights they calibrate, so `take_flats` takes a `binning` too: named,
it refuses, before anything moves, every requested filter whose record
is at another binning. Unnamed, each filter is taken at its record's
binning, which lets a train hold filters trained at different binnings
on purpose (luminance at 1x1, colour at 2x2). Either way each filter's
result names the binning its flats were taken at.

The provider never reads the binning from the camera. `rp` writes the
binning before every capture, `"1x1"` when the call names none, so
`get_camera_info`'s `bin_x`/`bin_y` report what the last capture left:
after a centering at bin 2 they read 2x2, whatever the next capture
names. The live binning is neither stamped on a record nor compared
against one.

`rp` checks a binning against the camera when it captures
([rp.md § Capture Tool Details](rp.md#capture-tool-details)): a
`train_flats` binning the camera cannot do fails the run at its first
probe, after cleanup, with `rp`'s message.

### The train lease

`train_flats` and `take_flats` run under a
[train lease](rp.md#train-lease) on their train, from their first call
to `rp` to the end of their cleanup. While the lease holds the train,
`rp` refuses at once every other workflow's capture through its camera,
move of its filter wheel and `open_cover` of its cover, so nothing lands
between two of the run's frames, and the cover state the run read is
the one it puts back. `get_flat_training` moves nothing and takes no
lease.

- **The caller's lease.** Both tools take an optional `lease_id`. Given
  one, the run makes every call that acts on the train under it: each
  `set_filter`, `calibrator_on` and `capture`, and the closing
  `open_cover`, carries the id. A night document passes its night's
  lease this way.
- **A lease of its own.** Without a `lease_id`, the run's first call
  takes one:
  `acquire_train_lease {lease_id: "<a fresh UUID>", train_ids: ["<train_id>"], holder: "calibrator-flats"}`,
  which claims no mount, so slews stay free while flats run, and keeps
  the default idle window. Another workflow's lease on a device of the
  train, the night's or a dark build's on a guiding train behind the
  same cover, refuses the acquire at once, and the tool answers with
  `rp`'s refusal, which names that lease, before anything moves. The
  run releases its lease after the cleanup on every exit, an acquire
  that was refused or cancelled included, so that a lease `rp` granted
  after the provider stopped waiting goes too. The release runs on the
  client a cancellation cannot reach. One that fails is logged, not
  raised: the lease ends on its own one idle window after the run's
  last call.
- **Kept alive.** A call in flight keeps the lease alive, so a frame of
  any length holds it. Between two calls, while `compute_image_stats`
  measures a probe, the run renews the lease it runs under with
  `renew_train_lease`.
- **The unsafe transition and a restart of `rp`.** Flats are taken
  while conditions are unsafe, and the unsafe transition ends every
  lease. The frame in flight runs to its end
  ([Cleanup and cancellation](#cleanup-and-cancellation)), and the
  run's next call is refused with `lease '<lease_id>' is not held:
  <why>`. So is its next call after a restart of `rp`, which forgets
  every lease.
  - With a lease of its own, the run acquires again under a fresh UUID,
    sends the refused call again under it, and goes on. A re-acquire
    refused because another workflow took a device of the train in
    between ends the run.
  - Under its caller's lease, the run ends at the refusal: it puts back
    what it can and answers with a tool error that carries `rp`'s
    refusal, so the caller learns at once that its lease ended. Taking the lease again is
    the caller's, and so is the choice to call the tool again.
  - A lease that ended idle is met as after the unsafe transition.
  - A lease an operator released ends the run, whoever took it: the
    refusal's reason tells a release from the unsafe transition and a
    restart. The run puts nothing back: the operator holds the devices
    now.
- **A put-back on a train another workflow holds.** A put-back refused
  because the run's lease is no longer held, after anything but an
  operator's release, is sent again without the id. On a train no lease holds, it runs as any call does. A reopen
  refused because another workflow's lease now holds the cover (`rp`'s
  `is held by lease <handle> (<holder>)`) leaves the cover to that
  holder: `cover_restored` is `false`, and the result names the cover
  and that lease, in `warnings`, or after the cause of a tool error.
  The opening `close_cover` and the cleanup's `calibrator_off` are
  securing calls, which `rp` admits past every lease, so the panel goes
  off whoever holds the train.

### `train_flats {train_id, filters?, brightness?, binning?, lease_id?}`

Learns the flat timing for a train. `brightness` is the ladder's
starting level; default the device maximum (whatever `calibrator_on`
reports when asked for none). `binning` (`"AxB"`, default `"1x1"`) is
the binning every probe is taken at and every record is stamped with
([Binning](#binning)). A train and filter hold one record, so training
at another binning replaces the record trained before. `lease_id` is
the caller's train lease, which the run makes its calls under
([The train lease](#the-train-lease)). Every step runs under the run's
lease, its caller's or its own.

1. Reads the cover state, closes the cover, lights the panel.
2. Per filter: moves the wheel, runs the [exposure search](#exposure-search)
   with the brightness ladder from `initial_duration` at `binning`, and
   **writes a record when it converges**. An unconverged search writes
   nothing and leaves any earlier record for that filter in place.
3. Turns the panel off; reopens the cover only if it started open;
   releases a lease of its own.

Result:

```jsonc
{
  "train_id": "main",
  "trained": [                        // one record per converged filter
    { "train_id": "main", "filter": "Luminance", "duration": "1s 200ms",
      "brightness": 127, "median_adu": 32100, "bin_x": 1, "bin_y": 1,
      "max_adu": 65535, "gain": 100, "offset": 10,
      "readout_mode": "PhotoGraphic DSO 16BIT",
      "camera_id": "main-cam", "trained_at": "2026-09-05T19:02:11Z" }
  ],
  "unconverged": [                    // per failure; nothing was written
    { "filter": "Blue", "best_duration": "30s", "median_adu": 9800 }
  ],
  "cover_restored": true,
  "warnings": []
}
```

**Partial success is a normal result**, not a tool error: a caller reads
`unconverged`. Progress: one `notifications/progress` tick per search
iteration, `progress` counting iterations across filters, `total`
absent (the ladder makes it unknowable), message naming the filter, the
exposure and the measured median.

### `take_flats {train_id, count, filters?, binning?, lease_id?}`

Captures `count` flats per filter at the trained timing and binning.
`binning` (`"AxB"`) is the binning the caller needs its flats at, the
binning of its lights; without it each filter is taken at its record's
([Binning](#binning)). `lease_id` is
the caller's train lease, as for `train_flats`. Every step runs under
the run's lease, its caller's or its own, so the camera facts the check
reads are the ones the flats are taken at.

1. **Checks the store before touching anything.** Every requested filter
   must have a record, and that record must match the live camera facts
   (`camera_id`, `max_adu`, `gain`, `offset`, `readout_mode` — read
   through `get_camera_info`) and, when the call names a `binning`, be at that
   binning. The call fails naming every untrained, stale or
   other-binning filter and, for a stale one, each field that changed;
   `rp` sees no actuation at all. `count` must be at least 1.
2. Reads the cover state, closes the cover.
3. Per filter: moves the wheel, `calibrator_on` at the record's
   `brightness`, captures `count` frames as `frame_type: "Flat"`,
   `light_source: "panel"` at the record's `duration` and binning.
4. Turns the panel off; reopens the cover only if it started open;
   releases a lease of its own.

Every frame is verified per [Verification](#verification) without
holding up the next exposure: the statistics of frame *n* are computed
while frame *n + 1* exposes.

Result:

```jsonc
{
  "train_id": "main",
  "filters": [
    { "filter": "Luminance", "duration": "1s 200ms", "brightness": 127,
      "binning": "1x1", "frames": 20,
      "out_of_range": [ { "image_path": "/data/flats/…_003.fits", "median_adu": 21000 } ] }
  ],
  "total_frames": 20,
  "cover_restored": true,
  "warnings": [ "…_003.fits: median 21000 ADU is outside 32767 ± 10 % — panel dimmer than when trained?" ]
}
```

Progress: one tick per frame, `progress` = frames captured so far,
`total` = `count` × number of filters, message naming the filter and
the frame index.

`take_flats` never writes the store: there is no write-back and no
aging model.

### `get_flat_training {train_id, filter?}`

The records for a train, or for one filter, each judged against the
live camera exactly the way `take_flats` judges it, so an operator can
see *why* a filter counts as untrained. Reads `get_train_info` and
`get_camera_info`; touches no device.

```jsonc
{
  "train_id": "main",
  "camera": { "camera_id": "main-cam", "max_adu": 65535, "gain": 120, "offset": 10,
              "readout_mode": "PhotoGraphic DSO 16BIT" },
  "records": [
    { "record": { …FlatRecord… }, "status": "stale",
      "stale": [ "gain changed from 100 to 120" ] },
    { "record": { …FlatRecord… }, "status": "trained", "stale": [] }
  ]
}
```

A train with no records answers an empty `records` list. An unknown
train is `rp`'s own error (`train not found: …`), relayed.

### Errors

Tool errors (`isError: true`, one text block) name the cause:

| Condition | Message shape |
|-----------|---------------|
| `rp` cannot be reached at `mcp_server_url` | `rp at <url> is unreachable: …` |
| Unknown train, train without camera or calibrator | `train not found: x` (rp's) / `train 'x' has no cover calibrator` |
| `filters` on a filterless train | `train 'x' has no filter wheel; do not pass filters` |
| Unknown filter name | `filter 'Ha' is not on train 'x' (wheel 'main-fw' has: Luminance, Red, Green, Blue)` |
| A wheel with no configured names, or an empty `filters` list | `the filter wheel 'main-fw' of train 'x' has no configured filters` / `filters must name at least one filter` |
| `count` of 0 | `count must be at least 1` |
| `take_flats` on untrained / stale / other-binning filters | `train 'x' is not ready for take_flats: Luminance untrained; Red stale (gain changed from 100 to 120); Green trained at 1x1, not 2x2 — run train_flats first` |
| Another workflow's lease holds a device of the train when the run takes its own ([The train lease](#the-train-lease)) | `rp`'s refusal, naming that lease; nothing has moved |
| The run's lease ended and the run cannot go on: an operator released it, it was the caller's, or the re-acquire was refused | the refused call's error, which carries `lease '<lease_id>' is not held: <why>`, or `rp`'s refusal of the re-acquire, after cleanup |
| A `train_flats` `binning` the camera cannot do ([Binning](#binning)) | `rp`'s refusal of the first probe, `capture: invalid binning 5x5: this camera bins at most 4 on x`, after cleanup |
| An `rp` tool failed mid-run (device error, aborted exposure) | the `rp` message, after cleanup |
| The caller cancelled | `cancelled: <reason>`, after cleanup |

A JSON-RPC error from the provider (a malformed argument object) is
relayed by `rp` as that JSON-RPC error.

### Cleanup and cancellation

Both actuating tools wrap their body in the same guard: read the cover
state before anything moves (a failed read aborts with nothing to clean
up), close the cover, run the body, then — **on every exit** —
`calibrator_off` and, only if the cover started `Open`, `open_cover`.
A lease of its own is released after that, on every exit
([The train lease](#the-train-lease)).
`cover_restored` in the result is `true` exactly when the cover started
open and was reopened; a cover that started closed has nothing to
restore.

Cleanup never masks the body's outcome. A `calibrator_off` failure is a
warning; an `open_cover` failure is a warning; and an `open_cover`
**refused by `rp`'s safety gate** (the night turned unsafe while the
flats ran — JSON-RPC error `-32010`) is a warning that says the cover
correctly stays closed — never a failure of the flats. If the unsafe
transition lands *during* an exposure, the exposure runs to its end:
`rp` neither cancels a panel-lit capture nor aborts its camera
(`rp.md` § SafetyMonitor Polling), so `train_flats` and `take_flats`
carry on through the transition, and only that closing `open_cover`
is refused. The transition also ends the run's lease: a run with a
lease of its own takes it again and carries on, and a run under its
caller's lease ends at its next call
([The train lease](#the-train-lease)).

A client cancellation (a stopped document, an operator cancel, the
caller's connection dropping) reaches the provider as
`notifications/cancelled` through `rp`'s proxy. The tool body watches
its request token: the in-flight `rp` call is cancelled with its own
`notifications/cancelled` (so `rp` aborts the exposure instead of
finishing it into the void), the body returns `cancelled: <reason>`,
and cleanup runs on a client whose token the cancellation cannot reach —
panel off, cover restored if it started open, a lease of its own
released. The body runs on its own
task, so cleanup completes even if the transport has stopped waiting
for the answer.

### Verification

No verification exposure. Every flat `take_flats` captures is measured
with `compute_image_stats` after the fact; a median outside 50 % of
`max_adu` ± `flat_warn_tolerance` (default 10 %) gets a `warn!` naming
the file and lands in the filter's `out_of_range` list and the result's
`warnings`. The run continues. A statistics call that fails is itself a
warning naming the file. The search's own convergence `tolerance` (5 %)
is a separate knob.

## Exposure search

The search is proportional:

```
new_duration = current_duration * (target_adu / measured_median)
```

with a doubling guard for a zero median, clamped above at the camera's
`exposure_max`. Convergence is a measured deviation within `tolerance`;
`max_iterations` bounds one pass.

**Rounding**: every exposure the search proposes, a pass's start and
each proportional step alike, is rounded to the nearest whole
millisecond, or below a millisecond to the nearest whole microsecond,
before the floor and the ceiling apply. The search converges within
`tolerance` of the target, 5 % by default, so a finer duration carries
nothing for a flat, and the probe the search takes is at the duration
it stores: the record, the tool results and the flats' file names read
`173ms`, not `173ms40us769ns`. A step that rounds to the floor is taken
at the floor. A duration clamped to the floor or the ceiling is that
bound, unrounded, so rounding never takes an exposure below the
camera's `exposure_min` or above its `exposure_max`.

**The floor**: a search never exposes shorter than the larger
of `min_exposure` (default `250ms`) and the camera's `exposure_min`. The
first exposure of a pass is at least the floor, and a step that *wants*
less than the floor ends the pass at once as **over-bright** — short
flats where shutter timing dominates are avoided by dimming the panel,
not by accepting them.

**The brightness ladder**: a pass that ends over the target — pinned
by saturation with no gradient to descend, or stopped at the floor —
halves the panel brightness (`calibrator_on` at `floor(brightness / 2)`)
and runs again from the last duration, never re-brightens, persists
across filters (the level that worked for one filter is the next one's
start), and stops at a floor of 1. A pass that ends *under* the target
is not retried: dimming further cannot help. Either stop reports the
filter as `unconverged` with the best duration and the last median.

**A refused step** ends the ladder the same way. A panel with a minimum
brightness refuses a level below it: `calibrator_on` fails with the
device's `INVALID_VALUE`, which `rp` relays as its ASCOM code ([rp.md
§ CoverCalibrator Tool Details](rp.md#covercalibrator-tool-details)).
The filter is `unconverged`, the result's `warnings` names it with the
level the panel refused and the device's message, the panel stays at the
last level it took, and the run goes on: the next filter starts at that
level. Any other
`calibrator_on` failure fails the run, because the panel's level is then
unknown and a record would name a brightness the panel may not be at.

## Store

One redb file, `calibrator-flats.redb`, with the `rp-targets`
conventions ([rp-targets.md](../crates/rp-targets.md)): a `meta` table
carrying `schema_version`, serde-tolerant record values (a field this
build adds defaults when absent; a field this build does not know is
ignored on read and dropped when the record is rewritten), a refusal to
open a file written by a newer build.

- **Path.** `store_path` when set; otherwise the platform state
  directory — `/var/lib/rusty-photon/calibrator-flats/` on Linux (the
  packaged unit's `StateDirectory=`), `%PROGRAMDATA%\rusty-photon\calibrator-flats\`
  on Windows, `~/Library/Application Support/rusty-photon/calibrator-flats/`
  on macOS (beside the config, as `rp` does) — resolved through
  `rusty-photon-config`. The parent directory is created on open.
- **Key.** Train id plus filter name, joined by the ASCII unit
  separator (U+001F). A filterless train stores under the bare train
  id — no made-up label, and an empty filter name is a different key.
  A train id or filter name that itself carries the separator is
  refused by the store rather than allowed to collide.
- **Record.** `train_id`, `filter` (or null), `duration`, `brightness`
  (the ladder level the search settled on), `median_adu`, `bin_x`,
  `bin_y` (the binning the search captured at), `max_adu`, `gain`,
  `offset` (null when the driver has none), `readout_mode` (the name of
  the camera's readout mode, `get_camera_info`'s `readout_mode_name`;
  null when `rp` reports none), `camera_id`, `trained_at` (RFC 3339,
  UTC).
- **Writes.** A converged search overwrites the record for the same
  train and filter; an unconverged search writes nothing. `take_flats`
  and `get_flat_training` never write.
- **Staleness.** A record is stale when any of `camera_id`, `max_adu`,
  `gain`, `offset`, `readout_mode` differs from what `get_camera_info`
  reports now; every changed field is named, as
  `<field> changed from <recorded> to <current>`. The readout mode is
  compared by name, as `rp` reports it, since an index means nothing
  once a camera SDK lists a mode more or less. A record that holds no
  readout mode reads stale against a camera that reports one
  (`readout_mode changed from none to PhotoGraphic DSO 16BIT`) until
  `train_flats` runs again for its filter, as a record without a gain
  does against a camera that reports one. The record's binning
  is not compared: it is the binning `take_flats` captures at
  ([Binning](#binning)).

## Configuration

The config file is required (`ConditionPathExists` on the packaged
unit): `mcp_server_url` has no sensible default. Run by the Windows SCM
without the file, the service stops at once with exit code 0, which the
failure actions leave alone (`ServiceRunner::condition_path_exists`;
[ADR-025](../decisions/025-config-gated-services-gate-themselves-on-windows.md)).
Run standalone, `--config` names it; when omitted the path resolves to
the platform default (`~/.config/rusty-photon/calibrator-flats.json` on
Linux, `%PROGRAMDATA%\rusty-photon\calibrator-flats.json` on Windows)
via `rusty-photon-config`.

```json
{
  "server": {
    "port": 11170,
    "bind_address": "0.0.0.0",
    "tls": null,
    "auth": null,
    "advertised_url": null
  },
  "mcp_server_url": "https://localhost:11115/mcp",
  "service_auth": { "username": "observatory", "password": "secret" },
  "ca_cert": "/etc/rusty-photon/pki/ca.pem",
  "tolerance": 0.05,
  "max_iterations": 10,
  "initial_duration": "1s",
  "min_exposure": "250ms",
  "flat_warn_tolerance": 0.10,
  "store_path": null
}
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `server` | object | `{ "port": 11170 }` | The shared `AdvertisingServerConfig` (`rusty-photon-server-config`): `port`, `bind_address`, optional `tls` / `auth` / `advertised_url`. `tls` and `auth` guard `/mcp` and `/health` alike; `advertised_url`, an `http://` or `https://` URL checked at load, admits its authority to the `/mcp` `Host` allowlist ([Transport](#transport)) |
| `mcp_server_url` | string | required | `rp`'s MCP endpoint, dialed per tool call |
| `service_auth` | object or null | null | HTTP Basic credential presented to `rp` — the observatory credential; sent only over verified HTTPS |
| `ca_cert` | string or null | null | PEM CA path used to trust a TLS-enabled `rp` |
| `tolerance` | float | 0.05 | Convergence: acceptable deviation of the measured median from the 50 % target |
| `max_iterations` | int | 10 | Search exposures per pass, per brightness level |
| `initial_duration` | humantime | `"1s"` | Where a filter's search starts |
| `min_exposure` | humantime | `"250ms"` | Search floor; the effective floor is the larger of this and the camera's `exposure_min` |
| `flat_warn_tolerance` | float | 0.10 | Verification band around the 50 % target for `take_flats` warnings |
| `store_path` | string or null | null | Override for the redb file (see [Store](#store)) |

`--port` / `--bind-address` override `server.port` / `server.bind_address`
from the command line. Unknown keys fail the load (`deny_unknown_fields`).

**Retired keys fail loud.** `camera_id`, `filter_wheel_id`,
`calibrator_id`, `filters`, `brightness` and `target_adu_fraction`, the
keys of a flat plan, are refused at load by name, with a message saying
where each value comes from instead, rather than with the generic
unknown-key error. There is no flat plan in the config: the train is a
tool argument, the filters come from the wheel, the fraction is fixed.

`calibrator-flats doctor [--config <file>] [--json]` diagnoses the config
read-only through the same load path — [doctor.md § Per-service
doctors](doctor.md). Doctor `--fix` wires `service_auth` and `ca_cert`,
and moves `mcp_server_url` to `https://` once `rp` serves TLS, like
every other MCP client of `rp`.

### Registration in `rp`

`rp` learns about the provider from a `plugins[]` entry
([rp.md § Tool Provider Registration](rp.md#tool-provider-registration)).
The registration carries the gate opt-out and the dependency list;
without the `gate` map the three tools come up gated:

```json
{
  "name": "calibrator-flats",
  "type": "tool_provider",
  "mcp_server_url": "https://localhost:11170/mcp",
  "auth": { "username": "observatory", "password": "secret" },
  "gate": { "train_flats": "none", "take_flats": "none", "get_flat_training": "none" },
  "requires_tools": [
    "get_train_info", "get_camera_info", "capture", "compute_image_stats",
    "set_filter", "get_cover_state", "close_cover", "open_cover",
    "calibrator_on", "calibrator_off",
    "acquire_train_lease", "renew_train_lease", "release_train_lease"
  ]
}
```

The `rp` tools the provider calls are exactly the `requires_tools` list,
the three lease tools among them for [the train lease](#the-train-lease).
`rp` refuses to start when a tool a plugin requires is missing from its
catalog, so a rig's `plugins[]` entry lists them where an `rp` that
serves the train lease is installed.
A train the tools address must list its cover calibrator first
([rp.md § Optical Trains](rp.md#optical-trains)).

## Module Structure

```
services/calibrator-flats/src/
  main.rs            CLI entry point (clap + ServiceRunner)
  lib.rs             ServerBuilder / BoundServer; the MCP Host allowlist
  config.rs          Config (server, rp client, search tunables, store_path); retired-key refusal
  doctor.rs          `doctor` subcommand
  error.rs           CalibratorFlatsError (thiserror)
  store.rs           FlatStore (redb), FlatRecord, CameraFacts, staleness
  mcp_client.rs      McpClient: rp-mcp-client wrapper; cancellable calls under the run's
                     train lease (rp-mcp-client's RunLease); FlatsRig impl
  workflow.rs        FlatsRig trait; train resolution; exposure search + ladder + floor;
                     train_flats / take_flats / get_flat_training bodies; the cover/panel guard
  tools.rs           rmcp ServerHandler: the three #[tool]s, progress relay, cancellation;
                     a run's own lease taken, renewed and released
  routes.rs          Axum router: GET /health, /mcp
```

## Testing Strategy

Testing follows the conventions in `docs/skills/testing.md`.

### BDD Tests (Cucumber)

`services/calibrator-flats/tests/features/flats_tools.feature` runs the
real three-process topology — OmniSim, calibrator-flats, `rp` with the
provider registered — and calls the tools **through `rp`'s proxy** with
the harness MCP client, exactly as a document would. The provider is
started before `rp` (it must answer `tools/list` on its own) with `rp`'s
port pinned in advance. Scenarios: the tools appear in the catalog
ungated; `train_flats` records a converged filter; an unconverged filter
is reported and writes nothing; `take_flats` refuses an untrained filter
and a stale record (naming the changed field) before actuating; it
captures the requested frames and warns on an out-of-range median;
`train_flats` stamps a record with the binning it trained at, 1x1 by
default, not the binning a capture before it left on the camera, and
`take_flats` takes its flats at the record's binning, whatever binning
the camera was left at, and refuses a filter trained at another binning
than the one it names; a binning the camera cannot do fails
`train_flats` with `rp`'s refusal, its panel off; a
cancelled `take_flats` turns the panel off and restores an open cover; a
refused `open_cover` after an unsafe transition is a warning, not a
failure — the cover `rp`'s transition closed is opened on the
simulator, as a close that failed leaves it, and the flats themselves
are trained while unsafe, which pins that every capture names the
panel as its light source. `train_lease.feature` pins [the train lease](#the-train-lease) in the
same topology: a run of its own holds its train under a lease of
`calibrator-flats`, claiming no mount, and gives it back; a run whose
train another workflow's lease holds is refused naming that lease, and
nothing moves; a run under its caller's lease makes its calls under it
and leaves the lease the caller's; a run of its own takes its lease
again after the unsafe transition and takes every flat; and a run under
its caller's lease ends at the unsafe transition with `rp`'s refusal,
its panel off.

`auth.feature` spawns only calibrator-flats with `server.tls` and
`server.auth` and proves `/health` and `/mcp` both require the
credential — and that `tools/list` answers with no `rp` running.
`doctor.feature` is the shared doctor smoke.

### Unit Tests

- Config: defaults, the `server` block, CLI overrides, retired keys
  named, unknown keys rejected, the default store path per platform.
- Store: round trip, overwrite, the filterless key, reopen, a newer
  schema refused, staleness per field.
- Workflow, against a `mockall` rig: the proportional step, its
  rounding and its clamps, the floor (a start below it is raised, a
  step below it ends the pass over-bright), the ladder (a refused step ends it and the run
  goes on; any other `calibrator_on` failure fails the run), train resolution and filter
  selection, the binning every probe and flat names (`train_flats`'s,
  1x1 by default, and the record's), `take_flats`'s pre-flight
  refusal actuating nothing, an other-binning filter's among them, the
  cleanup guard on success, error and cancellation, the refused reopen
  as a warning, unconverged-writes-nothing.
- Tools: the result shapes and the error text for the argument-level
  refusals.

Only the store's tests open a redb file. Every other unit test holds
its store in memory (`FlatStore::in_memory`): each redb commit flushes its
file, so a test on a file pays a flush per write and runs as slowly as
the disk answers.

## Future Considerations

- **Rotator-aware and per-filter-brightness flats**: taking
  flats at the light frames' rotator angle is a `take_flats` argument
  for a later plan; brightness is already per filter in the record.
- **Panel aging**: deliberately not modeled. If retraining
  becomes a chore, write-back of a corrected duration fits the record
  shape.
- **Two calibrator devices on one train**: a motorized dust
  cap plus a separate light panel needs capability-resolved addressing
  in `rp`'s train model.
