# guide-darks — Guide-Camera Dark Library Provider

## Overview

`guide-darks` is a tool provider ([rp.md § Plugin-Provided
Tools](rp.md#plugin-provided-tools)) that builds the
[guider](guider.md)'s dark library: for each exposure time, a **master
dark** of the guide camera, the mean of several dark frames. The guider
subtracts the master from every frame it takes at that exposure, and
leaves the defects it maps from it out of star detection and
measurement ([guider.md § Darks](guider.md#darks)).

It serves two tools through `rp`'s catalog, `build_guide_darks` and
`get_guide_darks`, and drives the rig by calling `rp`'s own primitive
tools as an MCP client. A build holds the guiding train under a
[train lease](#the-train-lease), closes its cover, takes the darks with
`rp`'s `capture`, reads their pixels from `rp`, combines them and hands
each master to the guider. The provider keeps nothing
of its own: the library is the guider's.

It is stage G8 of
[`docs/plans/native-guider.md`](../plans/native-guider.md), whose check
on rig2 is the rest of the stage.
[ADR-029](../decisions/029-the-guide-camera-s-darks-are-built-by-a-provider-through-rp.md)
records why a provider builds the library, and not the guider.

The service has no run surface of its own. MCP is the only way in, and
`/health` serves systemd, sentinel and `doctor`.

### Tenets

1. **A dark is the guider's frame with the light shut out.** Every dark
   is taken at the binning, the gain, the offset and an exposure the
   guider's frames are taken at, read from the guider before anything
   moves. A frame that comes back at other settings fails its exposure.
   A master taken at other settings would never serve the guider's
   frames.
2. **The provider closes the cover it can, and judges no frame.** On a
   train with a cover calibrator it closes the cover and turns the panel
   off. On a train without one, the operator has covered the guide
   scope, and the result says that no cover was closed. Neither the
   provider nor the guider judges whether a frame was dark.
3. **A bad request actuates nothing.** Every check runs before the cover
   moves: the train, the guider, the camera's identity, the exposures.
   A refused call moves nothing.
4. **Put things back.** A cover that was open when the build started is
   reopened at the end. One that was closed, or read as `Moving`,
   `Unknown` or `Error`, stays closed, because covered is the state that
   protects the optics. The panel stays off. Cleanup runs on every exit:
   success, error and cancellation alike.
5. **Partial success is a normal result.** Each exposure's master goes
   to the guider as soon as its frames are combined. A later failure
   leaves the masters already sent in the library.
6. **No actuation at startup.** The provider answers `tools/list` with
   no `rp` and no guider in sight, and connects to both lazily, per tool
   call. Nothing moves until a client asks for darks.

## Architecture

`guide-darks` is an MCP **server** (`/mcp`, registered in `rp` as a
`type: "tool_provider"` plugin), an MCP **client** of `rp` (the
standard `rp-mcp-client`), and an HTTP client of `rp`'s image and
equipment API and of the guider's API.

```
  operator / MCP client           rp (equipment gateway)            guide-darks (tool provider)
  ┌───────────────────┐           ┌────────────────────────┐        ┌───────────────────────────┐
  │ tools/call        ├──────────►│ proxy: build_guide_darks├──────►│ /mcp  build_guide_darks   │
  │ build_guide_darks │           │  (gate: none)          │        │  └─ combine, upload       │
  │ {train_id}        │◄──────────┤ progress + result      │◄───────┤                           │
  └───────────────────┘           │                        │        └──┬──────────────┬─────────┘
                                  │ MCP: get_train_info, get_camera_info,              │
                                  │  get_cover_state, close_cover, calibrator_off,     │
                                  │  capture, open_cover, acquire_train_lease,         │
                                  │  renew_train_lease, release_train_lease           ◄┘
                                  │ HTTP: GET /api/equipment,                          │
                                  │  GET /api/images/{id}/pixels                       │
                                  └────────────────────────┘                           │
                                  guider: GET /api/v1/darks, /api/v1/devices,          │
                                   /api/v1/guiding/stats, PUT /api/v1/darks/{exposure} ◄┘
```

The darks are ordinary captures of `rp`'s. Each is a FITS file and an
exposure document filed as a dark, so the frames a master was made from
stay on record. The build reads the guider `idle` before it takes its
first dark (step 1), and its [train lease](#the-train-lease) keeps
every other workflow's start of guiding off the train while it runs:
`rp` keeps no guard of its own between its captures and the guider's
exposures
([rp.md § The guide camera and the guider's run](rp.md#the-guide-camera-and-the-guiders-run)).

A build holds the guiding train under a
[train lease](#the-train-lease), its caller's or its own, from its
first call to `rp` to the end of its cleanup. No other workflow starts
guiding, captures through the guide camera or opens the cover in
between: `rp` refuses each at once, naming the build's lease, so a
start of guiding cannot land between two darks.

There is no cycle at startup. `rp` dials the provider once to discover
its tools, and the provider needs neither `rp` nor the guider to answer
`tools/list`. `rp`'s packaged unit orders itself `After=` this one, as
it does `calibrator-flats` and `focus-model`, so a cold boot finds the
provider up before `rp` dials it.

### Port

11174 (configurable). `/mcp` and `/health` share the `server` block:
the same `server.tls` and `server.auth` guard both, so `rp`'s
registration `auth` is the same observatory credential every other
first-party client presents.

### Transport

Stateless streamable HTTP with JSON responses (`legacy_session_mode =
false`, `json_response = true`), the stack `rp` itself serves. The
`Host` allowlist is the one `calibrator-flats` derives
([calibrator-flats.md § Transport](calibrator-flats.md#transport)), the
authority of `server.advertised_url` included, so `rp` can dial the
provider by hostname, by LAN address or by the public name an ACME
install gives it, not only through `localhost`. On an ACME install `rp`
dials `https://guide-darks.<domain>:11174/mcp`, and doctor writes that
URL into `server.advertised_url` ([doctor.md § ACME
convergence](doctor.md#acme-convergence)); without it the provider
refuses `rp`'s requests, and `rp` does not start.

### The train lease

A build runs under a [train lease](rp.md#train-lease) on the guiding
train.

- **What it keeps off.** The lease holds the train's devices, the guide
  camera and the cover among them, and drains the cameras behind the
  cover. While it holds them, `rp` refuses at once every other
  workflow's `start_guiding`, capture through those cameras and
  `open_cover`, the dusk document's among them, naming the lease and
  its holder. A second build on the train is refused at its acquire,
  before it reads the cover. The lease claims no mount, so slews stay
  free while a build runs.
- **The caller's lease.** `build_guide_darks` takes an optional
  `lease_id`. Given one, the build makes every call that acts on the
  train under it: each `capture`, and the closing `open_cover`, carries
  the id. A night document passes its night's lease this way.
- **A lease of its own.** Without a `lease_id`, the build's first call
  takes one:
  `acquire_train_lease {lease_id: "<a fresh UUID>", train_ids: ["<train_id>"], holder: "guide-darks"}`,
  which claims no mount and keeps the default idle window. Taken before
  the checks, it leaves no gap between the read of the guider and the
  first dark in which another workflow could start guiding. Another
  workflow's lease on a device of the train, the night's or a flats
  run's behind the same cover, refuses the acquire at once, and the
  tool answers with `rp`'s refusal, which names that lease, before
  anything moves. The build releases its lease after the cleanup on
  every exit, an acquire that was refused or cancelled included, so
  that a lease `rp` granted after the provider stopped waiting goes
  too. The release runs on the client a cancellation cannot reach. One
  that fails is logged, not raised: the lease ends on its own one idle
  window after the build's last call.
- **Kept alive.** A call in flight keeps the lease alive, so a dark of
  any length holds it. Between two calls, while it reads a dark back,
  combines a master and hands it to the guider, the build renews the
  lease it runs under with `renew_train_lease`.
- **The unsafe transition and a restart of `rp`.** Darks are taken
  while conditions are unsafe, and the unsafe transition ends every
  lease. The dark in flight runs to its end, and the build's next call
  is refused with `lease '<lease_id>' is not held: <why>`. So is its
  next call after a restart of `rp`, which forgets every lease.
  - With a lease of its own, the build acquires again under a fresh
    UUID, sends the refused call again under it, and goes on taking
    darks. A re-acquire refused because another workflow took a device
    of the train in between ends the build: the refusal fails the
    exposure it was taking, as a failed capture does, and the cleanup
    puts back what it can.
  - Under its caller's lease, the build ends at the refusal: the
    cleanup puts back what it can, and the build answers with a tool
    error that carries `rp`'s refusal, so the caller learns at once
    that its lease ended. The masters already sent stay in the
    guider's library. Taking the lease again is the caller's, and so
    is the choice to call the tool again.
  - A lease that ended idle is met as after the unsafe transition.
  - A lease an operator released ends the build, whoever took it: the
    refusal's reason tells a release from the unsafe transition and a
    restart. The build puts nothing back: the operator holds the
    devices now.
- **A put-back on a train another workflow holds.** A put-back refused
  because the build's lease is no longer held, after anything but an
  operator's release, is sent again without the id. On a train no lease holds, it runs as any call does. A reopen
  refused because another workflow's lease now holds the cover (`rp`'s
  `is held by lease <handle> (<holder>)`) leaves the cover to that
  holder: `cover` reads `closed`, and `warnings` names the cover and
  that lease. The `close_cover` and `calibrator_off` before the first
  dark are securing calls, which `rp` admits past every lease.
- **The guider.** The build still reads the guider `idle` and checks
  the camera's identity before anything moves
  ([`build_guide_darks`](#tools), step 1): a caller that guides under
  the lease it passes has to stop guiding first. The lease binds `rp`'s
  callers. A client of the guider's own API other than `rp`, such as a
  person's `curl`, can still start it mid-build, and its exposures then
  meet the build's darks on the camera, as two clients of any camera
  meet.

## Tools

Both tools are registered ungated (`"gate": "none"`) in `rp`'s config.
Darks are what an unsafe hour is for. `rp` takes a `Dark` capture while
conditions are unsafe and lets one in flight run on through the unsafe
transition (rp.md § Safety → [In-Flight Tool
Calls](rp.md#in-flight-tool-calls)). The optics are exposed only through
`open_cover`, which `rp` gates on its own, so the safety property holds
by composition. Nothing in the provider reads safety state.

### `build_guide_darks {train_id, exposures?, frames?, lease_id?}`

Builds a master dark of the guiding train's camera for each exposure,
and hands each one to the guider.

- `train_id`: the guiding train. A train whose `purpose` is not
  `guiding` is a tool error naming it.
- `exposures`: a list of humantime durations, default the configured
  `exposures`. The exposure the guider takes its frames at is added when
  the list lacks it, so a build always serves the guider as it is
  configured. Each must lie within the camera's `exposure_min` and
  `exposure_max`. A duplicate, or an empty list, is an error.
- `frames`: how many darks make a master, default the configured
  `frames`, at least 3 (see [The master](#the-master)).
- `lease_id`: the caller's train lease, which the build makes its calls
  under ([The train lease](#the-train-lease)).

Every step runs under the build's lease, its caller's or its own.

1. **Checks everything before anything moves.**
   - `get_train_info` gives the train's `purpose`, its camera and its
     cover calibrator.
   - The guider's `GET /api/v1/darks` gives the frame settings a master
     must be taken at: the exposure, the binning, and the gain and the
     offset when the guider's configuration sets them
     ([guider.md § `GET /api/v1/darks`](guider.md#get-apiv1darks)). A
     binning of `null`, from a guider that has not yet read its
     camera's sensor type, refuses the build.
   - The guider's `GET /api/v1/guiding/stats` must read `idle`. A guider
     in any other state refuses the build:
     `the guider is looping; darks are taken while it is idle`.
   - The guider's camera must be the train's camera. The `unique_id` the
     guider reports in `GET /api/v1/devices` is compared with the one
     `rp`'s session bound for the train's camera (`GET /api/equipment`),
     as `rp` compares them before it starts guiding
     ([rp.md § Guider Service](rp.md#guider-service)). A difference
     refuses the build, naming both ids. So does an id that is missing
     or blank: a master of another camera would be uploaded for the
     guider's.
   - `get_camera_info` gives the camera's exposure range, against which
     every exposure is checked.
2. **Shuts out the light.** On a train with a cover calibrator:
   `get_cover_state`, then `close_cover {train_id}` and `calibrator_off`.
   A failed read of the cover's state ends the build with nothing moved.
   On a train without one nothing moves: the operator has covered the
   guide scope.
   - The cover darkens every train it is first in, and `close_cover`
     names them in its `trains`. On a rig whose flat panel covers the
     main telescope as well as the off-axis guider, the build's lease
     holds the cover and drains the main camera behind it, so no other
     workflow exposes through the main camera while the build runs
     ([The train lease](#the-train-lease)). The provider checks no
     other camera behind the cover.
3. **Per exposure, shortest first:**
   1. `frames` captures, each
      `capture {train_id, duration, binning: "<b>x<b>", frame_type: "Dark"}`,
      with the `gain` and the `offset` when the guider's configuration
      sets them. Each frame is read back as it is taken: its document
      through `GET /api/documents/{document_id}` and its pixels through
      `GET /api/images/{document_id}/pixels`. A dark `rp` does not serve
      back fails its exposure, and the build goes on to the next.
   2. The frames must agree with one another and with the settings asked
      for. Their size is the camera's at the binning, and the binning,
      gain and offset their documents record are the ones asked for,
      or, where the guider sets none, the same in every frame, as is
      the readout mode. A frame that does not agree fails the exposure,
      and so does one whose document lacks a value the others record,
      as after a read of `rp`'s that got no answer.
   3. The master is made ([The master](#the-master)) and sent to the
      guider with `PUT /api/v1/darks/{exposure}`
      ([guider.md § `PUT /api/v1/darks/{exposure}`](guider.md#put-apiv1darksexposure)).
      The guider's answer goes into the result: the defects it mapped.
      A refusal of the guider's (`dark_rejected`) fails that exposure,
      and the build goes on to the next.

   A failed capture fails its exposure, and the build ends there: a
   camera that has stopped exposing will not take the next exposure's
   frames either.
   The result reports it as partial success: `failed` names that
   exposure with `rp`'s message and each exposure after it as not taken,
   and `built` holds the masters already sent.
   A dark is taken while conditions are unsafe, and one in flight at the
   unsafe transition runs to its end, so a build goes on through the
   transition. The transition also ends the build's lease: a build with
   a lease of its own takes it again and goes on, and a build under its
   caller's lease ends at its next dark
   ([The train lease](#the-train-lease)).
4. **Puts things back,** on every exit
   ([Cleanup and cancellation](#cleanup-and-cancellation)).

Result:

```jsonc
{
  "train_id": "guide",
  "camera_id": "guide-cam",
  "settings": { "binning": 2, "gain": 30, "offset": 10, "readout_mode": 0 },
  "built": [
    { "exposure": "1s", "frames": 5, "noise_adu": 3.1, "defects": 188,
      "documents": ["0b1c…", "…"] },
    { "exposure": "2s", "frames": 5, "noise_adu": 3.3, "defects": 212,
      "documents": ["…"] }
  ],
  "failed": [ { "exposure": "6s", "error": "the guider refused the master: the master's defect map holds 120412 pixels, 5.73 % of the frame's, more than darks.max_defect_fraction (0.05) allows: …" } ],
  "cover": "reopened",
  "warnings": []
}
```

- `settings` are the binning, gain, offset and readout mode the darks
  were taken at, as their documents record them. Each of the last three
  is `null` for a driver that does not implement it.
- `noise_adu` is the darks' noise ([The master](#the-master)), and
  `documents` are `rp`'s exposure documents of the frames, in the order
  they were taken.
- A `failed` entry's `error` is the cause: `rp`'s message for a failed
  capture, the guider's for a refused master, a disagreement among the
  darks naming the dark. A dark refused because the build's own lease
  is no longer held carries `rp`'s `lease '<lease_id>' is not held:
  <why>` after an operator's release, or `rp`'s refusal of the
  re-acquire. Under its caller's lease the build answers a tool error
  instead, with no result
  ([The train lease](#the-train-lease)). An exposure after a failed
  capture reads
  `not taken: the build ended when a dark of <exposure> failed`.
- `cover` is `reopened` when the cover started open and was reopened,
  `closed` when it stays closed (it started closed, or the reopen
  failed, which `warnings` says), and `none` on a train with no cover
  calibrator.
- **Partial success is a normal result**, not a tool error: a caller
  reads `failed`.

Progress: one `notifications/progress` tick per frame, `progress`
counting frames across exposures and `total` the exposures times
`frames`, the message naming the exposure and the frame.

### `get_guide_darks {}`

The guider's library as `GET /api/v1/darks` answers it: the frame
settings a master must be taken at, the exposure of the master the
guider's loop uses, and each master's record. It moves nothing, reads
nothing of `rp`'s.

### The master

- **The mean of the darks.** Each pixel of the master is the mean of
  that pixel over the frames, rounded to a whole ADU, as the `Int32`
  pixels the guider is sent hold. The rounding adds a noise of 0.29 ADU,
  in quadrature with the master's own. A plain mean
  lets a cosmic-ray hit into one pixel at a fraction of its height,
  which the defect map then marks
  ([guider.md § Darks](guider.md#darks)). At guide exposures such a hit
  is rare, and it costs one mapped pixel.
- **The darks' noise** is the noise of one dark from frame to frame:
  for each pair of consecutive frames, the standard deviation of their
  difference, estimated as the guider estimates a frame's background
  ([guider.md § Star selection and measurement](guider.md#star-selection-and-measurement)),
  divided by √2; and the median of those over the pairs. A difference
  holds no amp glow, gradient or fixed pattern, since each dark holds the
  same; what is left is the noise that averages down in the master, and
  that a frame less its master is left with. The guider maps the
  master's defects against it, or against the master's own scatter
  where the camera's fixed pattern makes that the larger
  ([guider.md § Darks](guider.md#darks)).
- **At least three frames.** The master's own noise is the darks' noise
  divided by the square root of `frames`. The guider maps a pixel that
  stands above the dark around it by three times the darks' noise or
  more. With
  three frames, a pixel of the master's noise alone reaches that less
  than once in a master; with one or two, hundreds of pixels would.
- **What a master holds** is what the guider stores: the camera's
  pixels at the binning, unsummed on a colour sensor. The guider reads
  the master as it reads the camera
  ([guider.md § Sensor handling](guider.md#sensor-handling)).
- **What its record says of the camera**
  ([guider.md § `PUT /api/v1/darks/{exposure}`](guider.md#put-apiv1darksexposure)):
  the `UniqueID` that `rp` and the guider both report, the sensor size
  and type the guider's `GET /api/v1/devices` reports, and the binning,
  gain, offset and readout mode the frames' documents record.

### Errors

Tool errors (`isError: true`, one text block) name the cause. An error
of one of `rp`'s tools is `rp`'s message after the tool's name, as
`get_train_info: train not found: x`:

| Condition | Message shape |
|-----------|---------------|
| `rp` cannot be reached at `mcp_server_url` | `rp at <url> is unreachable: …` |
| The guider cannot be reached at `guider.url` | `the guider at <url> is unreachable: …` |
| Unknown train, or a train that is not the guiding train | `get_train_info: train not found: x` / `train 'x' is not a guiding train` |
| Another workflow's lease holds a device of the train when the build takes its own ([The train lease](#the-train-lease)) | `acquire_train_lease: …`, `rp`'s refusal naming that lease; nothing has moved |
| The guider not idle | `the guider is <state>; darks are taken while it is idle` |
| The guider has not read its camera | `the guider has not read its camera's sensor type yet` |
| The guider's camera is not the train's | `the guider's camera is '<id>', and train 'x''s camera 'guide-cam' is '<id>'` / `… reports no unique_id` |
| An exposure out of range, a duplicate, an empty list, one that is not positive or not a duration | `exposure 500us is below the camera's minimum 1ms` / `exposure 2s is listed twice` / `exposures must name at least one exposure` / `exposure 0s is not positive` / `exposure "soon" is not a duration: …` |
| `frames` below 3 | `frames must be at least 3` |
| The cover could not be closed or the panel turned off | `close_cover: …` / `calibrator_off: …`, `rp`'s message, after cleanup |
| The caller cancelled | `cancelled: <reason>`, after cleanup |

A JSON-RPC error from the provider (a malformed argument object) is
relayed by `rp` as that JSON-RPC error.

### Cleanup and cancellation

The build wraps its body in the guard `calibrator-flats` uses
([calibrator-flats.md § Cleanup and
cancellation](calibrator-flats.md#cleanup-and-cancellation)). On every
exit, only if the cover started `Open`, it calls `open_cover`, and then
releases a lease of its own ([The train lease](#the-train-lease)). The
panel was turned off before the first frame, and nothing turns it on.

Cleanup never masks the body's outcome. An `open_cover` failure, and an
`open_cover` refused by `rp`'s safety gate (JSON-RPC error `-32010`,
the cover correctly staying closed), are warnings, never a failure of
the build.

A client cancellation reaches the provider as `notifications/cancelled`
through `rp`'s proxy. The in-flight `rp` call is cancelled with its own
`notifications/cancelled`, so that `rp` aborts the exposure instead of
finishing it into the void. The body returns `cancelled: <reason>`, and
cleanup and the release of a lease of its own run on a client the
cancellation cannot reach. The masters
already sent stay in the guider's library. The body runs on its own
task, so cleanup completes even if the transport has stopped waiting for
the answer.

## Configuration

The config file is required (`ConditionPathExists` on the packaged
unit): `mcp_server_url` and `guider.url` have no sensible default. Run
by the Windows SCM without the file, the service stops at once with exit
code 0, which the failure actions leave alone
([ADR-025](../decisions/025-config-gated-services-gate-themselves-on-windows.md)).
Run standalone, `--config` names it; when omitted the path resolves to
the platform default (`~/.config/rusty-photon/guide-darks.json` on
Linux, `%PROGRAMDATA%\rusty-photon\guide-darks.json` on Windows)
through `rusty-photon-config`.

```json
{
  "server": { "port": 11174, "bind_address": "0.0.0.0" },
  "mcp_server_url": "https://localhost:11115/mcp",
  "service_auth": { "username": "observatory", "password": "secret" },
  "ca_cert": "/etc/rusty-photon/pki/ca.pem",
  "guider": {
    "url": "https://localhost:11129",
    "auth": { "username": "observatory", "password": "secret" }
  },
  "exposures": ["1s", "2s", "3s", "4s", "5s", "6s"],
  "frames": 5
}
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `server` | object | `{ "port": 11174 }` | The shared `AdvertisingServerConfig` (`rusty-photon-server-config`): `port`, `bind_address`, optional `tls` / `auth` / `advertised_url`. `tls` and `auth` guard `/mcp` and `/health` alike; `advertised_url`, an `http://` or `https://` URL checked at load, admits its authority to the `/mcp` `Host` allowlist ([Transport](#transport)) |
| `mcp_server_url` | string | required | `rp`'s MCP endpoint, dialed per tool call. `rp`'s image and equipment API is read on the same server |
| `service_auth` | object or null | null | HTTP Basic credential presented to `rp`, the observatory credential; sent only over verified HTTPS |
| `ca_cert` | string or null | null | PEM CA path used to trust a TLS-enabled `rp` and guider |
| `guider.url` | string | required | The guider's server, an `http://` or `https://` URL |
| `guider.auth` | object or null | null | HTTP Basic credential presented to the guider; sent only over verified HTTPS |
| `exposures` | array of humantime | `["1s", "2s", "3s", "4s", "5s", "6s"]` | The exposures a build makes masters for when the call names none. 1 s to 6 s is the range PHD2's dark library defaults to ([`darks_dialog.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/264a64d21710967bd37fcfab3004747cf1cae0a0/src/darks_dialog.cpp)) |
| `frames` | int | `5` | The darks a master is made of, at least 3. PHD2's dark library takes 5 for each exposure by default (the same file) |

`--port` and `--bind-address` override `server.port` and
`server.bind_address` from the command line. Unknown keys fail the load
(`deny_unknown_fields`), and so does an `exposures` list that is empty,
holds a duplicate or a duration that is not positive, and a `frames`
below 3.

`guide-darks doctor [--config <file>] [--json]` diagnoses the config
read-only through the same load path ([doctor.md § Per-service
doctors](doctor.md#per-service-doctors-and-aggregation-d5)). Doctor's
client-target joins cover both of its clients: `--fix` wires
`service_auth`, `guider.auth` and `ca_cert`, and moves `mcp_server_url`
and `guider.url` to `https://` once `rp` and the guider serve TLS.

### Registration in `rp`

`rp` learns about the provider from a `plugins[]` entry
([rp.md § Tool Provider Registration](rp.md#tool-provider-registration)).
The registration carries the gate opt-out and the dependency list;
without the `gate` map the two tools come up gated:

```json
{
  "name": "guide-darks",
  "type": "tool_provider",
  "mcp_server_url": "https://localhost:11174/mcp",
  "auth": { "username": "observatory", "password": "secret" },
  "gate": { "build_guide_darks": "none", "get_guide_darks": "none" },
  "requires_tools": [
    "get_train_info", "get_camera_info", "get_cover_state",
    "close_cover", "open_cover", "calibrator_off", "capture",
    "acquire_train_lease", "renew_train_lease", "release_train_lease"
  ]
}
```

The `rp` tools the provider calls are exactly the `requires_tools` list,
the three lease tools among them for [the train lease](#the-train-lease).
`rp` refuses to start when a tool a plugin requires is missing from its
catalog, so a rig's `plugins[]` entry lists them where an `rp` that
serves the train lease is installed.
A guiding train whose cover the build is to close lists its cover
calibrator first ([rp.md § Optical Trains](rp.md#optical-trains)).

`rp` files each dark under its `session.file_naming_pattern`. A pattern
that names `{sensor_temp}` renders it `NA` for a guide camera with no
temperature sensor, so the rig's one pattern files that camera's darks
too. It renders `NA` as well for a temperature read that fails or does
not answer within 3 s
([rp.md § Capture Tool Details](rp.md#capture-tool-details), *Sensor
temperature*).

## Module Structure

```
services/guide-darks/src/
  main.rs            CLI entry point (clap + ServiceRunner)
  lib.rs             ServerBuilder / BoundServer; the MCP Host allowlist
  config.rs          Config (server, rp client, guider client, exposures, frames)
  doctor.rs          `doctor` subcommand
  error.rs           GuideDarksError (thiserror)
  mcp_client.rs      McpClient: rp-mcp-client wrapper; cancellable calls under the build's
                     train lease (rp-mcp-client's RunLease); the DarksRig impl
  guider_client.rs   The guider's darks, devices and stats endpoints, and the upload
  master.rs          The mean of the frames and the darks' noise
  workflow.rs        DarksRig trait; the checks; the build body; the cover guard
  tools.rs           rmcp ServerHandler: the two #[tool]s, progress relay, cancellation;
                     a build's own lease taken, renewed and released
  routes.rs          Axum router: GET /health, /mcp
```

## Testing Strategy

Testing follows the conventions in `docs/skills/testing.md`.

### BDD Tests (Cucumber)

`services/guide-darks/tests/features/build_guide_darks.feature` runs
the whole path. Its processes:

- `guide-simulator-alpaca`'s camera and mount;
- OmniSim's cover calibrator;
- the `guider` binary, a client of the simulated camera and mount;
- `rp`, with the simulated camera as its guiding train's camera, the
  cover calibrator first in that train and the provider registered;
- the provider.

The scenarios call the tools through `rp`'s proxy with the harness MCP
client, as an operator's client would. The simulated camera is covered
for them ([guide-simulator.md § The image](../crates/guide-simulator.md#the-image)):
it renders no stars and no sky, only its bias, its noise and its hot
pixels. Its hot pixels are the defects the scenarios find. The
scenarios:

- **The catalog.** Both tools appear in `rp`'s catalog, ungated.
- **A build.** It closes the cover and turns the panel off. It takes
  `frames` darks for each exposure at the guider's binning, gain and
  offset, with the guider's exposure among them. It reopens a cover that
  started open, and leaves closed one that started closed.
- **The masters serve.** The guider's library then holds a master for
  each exposure, whose defects include every hot pixel of the simulated
  camera, and a loop started on the uncovered camera reports the master
  of its exposure in use.
- **No cover.** A train with no cover calibrator moves no cover and says
  so.
- **Refusals before anything moves.** A train that is not the guiding
  train, a guider that is not idle, a guider on another camera, an
  exposure outside the camera's range each refuse the build, and the cover and the camera are untouched.
- **Through the unsafe transition.** A build that the roof's monitor
  turns unsafe in the middle of goes on taking its darks, under a lease
  of its own that it takes again, and leaves the cover closed when `rp`
  refuses to reopen it.
- **A start of guiding refused mid-build.** While a build holds its
  lease, a `start_guiding` sent through `rp` is refused at once, naming
  the build's lease and `guide-darks`. The build goes on and builds
  every master.
- **A train another workflow holds.** A build while another lease
  holds the guiding train is refused at once, naming that lease, and
  the cover and the camera are untouched.
- **Under its caller's lease.** A build given a `lease_id` takes its
  darks under it, takes no lease of its own and leaves the lease the
  caller's. When the unsafe transition ends that lease mid-build, the
  build ends at its next dark with a tool error that carries `rp`'s
  refusal, the cover left closed while `rp` refuses to reopen it; the
  masters already sent stay in the guider's library.
- **Cleanup.** A cancelled build reopens a cover that started open, and
  keeps the masters already sent.

The scenarios that name the lease are in `train_lease.feature`, the
rest in `build_guide_darks.feature`.

`auth.feature` spawns only the provider with `server.tls` and
`server.auth`, and proves that `/health` and `/mcp` both require the
credential, and that `tools/list` answers with neither `rp` nor the
guider running. `doctor.feature` is the shared doctor smoke.

### Unit Tests

- Config: defaults, the `server` block, CLI overrides, unknown keys
  rejected, the refusals of `exposures` and `frames`.
- The master: the mean and its rounding, the noise as the median of the
  frames' noises, frames that do not agree.
- Workflow, against a fake rig and a fake guider: every refusal before
  anything moves, the guider's exposure added to the list, the order of
  exposures, a refused upload that fails one
  exposure and goes on, a failed capture that ends the build, the
  cleanup guard on success, error and cancellation, and the refused
  reopen as a warning.
- Tools: the result shapes and the error text for the argument-level
  refusals.

## Joining the workspace

`guide-darks` is one more first-party service, and it is entered
wherever the workspace lists its services by hand: the workspace
`Cargo.toml` and its Bazel targets, the service table of the root
`README.md` and of [workspace.md](../workspace.md), the packaging lists
and port table of `tools/rusty-photon-ci`, a `pkg/` directory with its
unit, its package scripts and its `doctor.toml`, the doctor catalog,
sentinel's list of services that are not Alpaca devices, and a fragment
of the Windows installer. `rp`'s packaged unit gains it in its
`After=` line. Its Homebrew formula is made from its `pkg/` directory
and its `Cargo.toml`.

## Future Considerations

- **The main camera's darks.** `rp` files a dark like any capture, and
  stacking software builds a light frame's masters from those files. A
  build of darks for each rung of an imaging plan, on a cloudy night, is
  a different workflow ([rp.md § Future
  Considerations](rp.md#future-considerations)).
- **A rebuild when the sensor's temperature has moved.** The guide
  cameras on the rigs are uncooled, and a dark current changes with the
  temperature. The defect map takes what subtraction then leaves
  ([guider.md § Darks](guider.md#darks)), and a client that knows the
  night is far warmer or colder than when the library was built builds
  it again.
