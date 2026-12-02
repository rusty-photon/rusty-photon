# ADR-029: The guide camera's darks are built by a provider through `rp`

## Status

Accepted (2026-12-01, by the owner), at the design of the native
guider's stage G8 ([`docs/plans/native-guider.md`](../plans/native-guider.md)).
The provider is designed in
[`docs/services/guide-darks.md`](../services/guide-darks.md), and the
guider's use of its darks in
[`docs/services/guider.md` § Darks](../services/guider.md#darks). It
changes nothing
[ADR-024](024-native-guider-as-a-standalone-alpaca-client-service.md)
decides.

## Context

On rig2's first night under the native guider, 2026-11-28, a loop kept
a hot pixel pair of the QHY5III678M as its only guide star (issue
[#1974](https://github.com/rusty-photon/rusty-photon/issues/1974),
[the record](../validation/2026-11-28-guider-bring-up-rig2/README.md)).
The guider's one defence against hot pixels was the shared detection's
suppression, which works from each frame alone. It judged the pair
against the frame's background, and the frame was lit unevenly while
the flat panel's cover opened. #1974's fix judges a pixel against the
sky around it as well. A frame alone still cannot tell a defect with a
body of five pixels or more, such as a warm cluster or a column
segment, from a star, nor a faint undersampled star from a hot pixel.
Issue [#1977](https://github.com/rusty-photon/rusty-photon/issues/1977)
asks for what can: darks, which hold nothing but the sensor's own
signal, kept and applied to every frame. PHD2 keeps a dark library and
a bad-pixel map for the same reason.

Two facts shape where the darks come from:

1. **Only a covered camera takes a dark.** The guide cameras on the
   rigs have no shutter, and `qhy-camera` refuses an exposure with
   `Light` false, since its SDK cannot close one. A dark is a frame
   taken behind a closed cover, or behind a cap an operator put on.
2. **Only `rp` moves the cover.** `rp` owns the cover calibrators: it
   gates `open_cover` on safety, emits the cover's events, and knows
   from its train model that the flat panel over the main telescope
   darkens the off-axis guide camera too. ADR-024 decision 5 fixes the
   guider's authority over devices: `PulseGuide` on the mount, the
   exposure members and the frame settings on the camera, nothing else.

The owner settled that the darks are built as PHD2's wizard builds its
library: the cover closed, several frames at each exposure time, and
their mean as that exposure's dark. The guider subtracts each dark and
maps its defects. `session-runner`'s night schedule has no part in it,
and `rp` gains no tool of its own for it. Three shapes were weighed on
2026-12-01.

1. **The guider moves the cover itself**, as an Alpaca client of the
   cover calibrator. It would be a second commander of a device `rp`
   owns. It would open the cover with no safety gate, and could close
   the flat panel over the main camera in the middle of `rp`'s imaging,
   unseen by `rp`'s train model. It also breaks ADR-024 decision 5.
2. **The guider is a tool provider of its own.** It serves the build
   tool in `rp`'s catalog, asks `rp` to close and reopen the cover, and
   takes the darks with its own camera loop.
   - For it: the darks are the guider's frames by construction, at its
     binning, gain, offset and colour-sensor reading. Nothing moves
     between processes but the cover's requests, and no new process is
     needed.
   - Against it: the guider gains an MCP client of `rp`, with its
     credential and a doctor join, and `rp` configures the guider twice,
     as its guiding service and as a plugin. The guider, a control loop,
     takes on a workflow. Its darks serve nothing but the guider.
3. **A new tool provider**, a sibling of `calibrator-flats`. It closes
   the guiding train's cover with `rp`'s tools, takes the darks with
   `rp`'s `capture`, reads their pixels from `rp`, combines them, and
   sends each master to the guider.
   - For it: `rp` stays a gateway of primitives, and the guider stays a
     control loop that is a client of nothing but its two devices. The
     cover is moved by the composition `calibrator-flats` already uses:
     closed, the panel off, reopened only if it started open, cleanup on
     every exit. The darks are `rp`'s records, filed as darks like any
     other. `rp`'s guide camera guard takes each of them only with the
     guider idle, and keeps `rp`'s own starts of guiding off while one is
     in flight.
   - Against it: a new process, with its packages, its units and its
     place in every hand-kept list. The darks are not the guider's
     frames: `rp`'s `capture` wrote the binning and the full frame but
     not the gain or the offset, and the guider writes its own only when
     it starts to expose. The pixels travel twice, from `rp` to the
     provider and from the provider to the guider.

## Decision

**The guide camera's dark library is built by a new tool provider,
`guide-darks`, through `rp`'s tools (shape 3).** The guider stores the
masters it is sent, subtracts the one that serves its frames, and maps
each master's defects into hot pixels that detection and measurement
leave out.

**`rp`'s `capture` writes the gain and the offset a call names**, and
reads them back as it reads the binning back. That a capture could not
set them is a gap in `rp`: every frame that must match frames taken at
known settings needs it, and the guide camera's darks are the first. It
closes shape 3's frame-settings gap. The provider reads the guider's
frame settings from the guider and captures at them, and the guider
uses a master only when the settings it was taken at are the camera's
when the guider starts to expose.

## Consequences

- **`rp`:** `capture` gains `gain` and `offset`
  ([rp.md § Capture Tool Details](../services/rp.md#capture-tool-details)).
  `rp` gains no tool for darks, and knows nothing of the library.
- **The guider:** a dark library in its state directory, four endpoints
  to store, list, read and clear it, the reads of `Gain`, `Offset` and
  `ReadoutMode` when it starts to expose, and the subtraction and the map
  in every frame a master serves. Its authority over devices is as
  ADR-024 decides: it reads three properties more and commands nothing
  more.
- **`guide-darks`:** a tool provider on port 11174, an MCP client of
  `rp` and an HTTP client of `rp`'s image and equipment API and of the
  guider. It keeps no state of its own.
- **No judgement of darkness.** Neither the provider nor the guider
  judges whether a frame was dark. A train with a cover calibrator has
  its cover closed and its panel turned off. On a train without one the
  operator covers the guide scope, and the build says that it closed no
  cover. PHD2 judges nothing either; it asks its user to cover the
  scope.
- **Each master is of one exposure, at one set of settings.** A change
  of `camera.exposure`, the binning, the gain, the offset or the
  camera's readout mode leaves the
  library without a master that serves until it is built again. The
  provider builds a master for the guider's own exposure in every
  build.
- **The temperature is not tracked.** The rigs' guide cameras are
  uncooled. The defect map takes in what a dark current that has moved
  leaves behind, and a client rebuilds the library when the sky is far
  warmer or colder than when it was built.
