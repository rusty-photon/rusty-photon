# `guide-simulator-alpaca` Crate Design

[`guide-simulator`](guide-simulator.md)'s mount and sky behind an
ASCOM Alpaca Camera and an ASCOM Alpaca Telescope, on the wall clock. The
`guider` service's BDD scenarios run the service against these devices
([guider.md § Testing](../services/guider.md#testing)), and so does one
feature of `rp`'s, with `rp` connecting them as on a rig: the camera's frames
show the stars where the simulated mount points, and the guider's pulses
move them. A scenario scripts the devices from the test process: it parks
the mount, makes the camera fail its frames or stop answering, and reads
back every pulse and every exposure the guider asked for.

This is test infrastructure: a dev-dependency, `testonly` in Bazel. It
serves plain HTTP on the loopback interface, with no TLS and no
authentication.

## Two servers, one simulation

`SimDevices::start` binds two Alpaca servers on `127.0.0.1`, each on a port
the system picks:

- **the camera's server** serves Camera 0;
- **the mount's server** serves Telescope 0.

Both draw on one `guide-simulator` `Simulator`, so a pulse on the mount
moves the stars in the camera's next frame. They are two servers because
a rig's camera and mount are served by two drivers: a scenario can make
one stop answering, its device list included, while the other answers.
Each server lists its device in `GET /management/v1/configureddevices`
with the `UniqueID` the configuration gives it.

## The wall clock

The simulation's time is the time since `SimDevices::start`, read from
the system's monotonic clock. Each call runs the simulation up to that
time before it acts, so the mount drifts, tracks and ends its pulses as
real time passes, whether anyone calls or not.

**An exposure is rendered when it starts.** `StartExposure` runs a copy
of the simulated mount over the whole exposure at once and renders the
frame from its course; the mount itself stays on the wall clock. So
nothing runs ahead of the wall clock, and an exposure that is aborted or
dropped leaves nothing behind: the next exposure and the next pulse start
when they are asked for.

The frame shows the mount as it moves with nothing sent to it during the
exposure. A pulse, a slew or a park sent while it runs acts when it is
sent and shows from the next frame on. The guider never pulses during an
exposure ([guider.md § The camera loop](../services/guider.md#the-camera-loop)),
and a scenario that wants a pulse in a frame sends it before the
exposure. A scripted slew that ends before the exposure does is over by
the guider's next mount check, so a scenario that wants the guider to see
a slew makes it longer than an exposure, as a real slew is.

## The camera

| Member | Behaviour |
|---|---|
| `CameraXSize`, `CameraYSize` | The simulated sensor's width and height |
| `PixelSizeX`, `PixelSizeY` | `camera.pixel_size_um` at the start, which a scenario can change. The simulation's pixel scale is its own; a scenario chooses the focal length it gives the guider so the two agree |
| `SensorType` | `Monochrome`, or `RGGB` with Bayer offsets 0, as the simulated sensor is |
| `MaxADU` | `camera.max_adu`, which may lie above the sensor's clip, as `qhy-camera`'s does |
| `MaxBinX`, `MaxBinY` | `camera.max_bin` |
| `BinX`, `BinY` | 1 up to `camera.max_bin`, the same on both axes. A binned pixel is the sum of the sensor's pixels in its cell, held to the clip |
| `StartX`, `StartY`, `NumX`, `NumY` | The region, in binned pixels. A connect sets the full frame at bin 1 |
| `Gain`, `Offset` | Kept and reported, 0 to 1,000; they change nothing in the frame |
| `ReadoutModes`, `ReadoutMode` | `camera.readout_modes`, and the index of the one the camera is in: 0 at a connect, then whatever a client sets inside the list. A mode changes nothing in the frame. With an empty `camera.readout_modes`, the default, both answer `NOT_IMPLEMENTED`, as a camera without readout modes does |
| `CanAbortExposure` | `camera.can_abort_exposure` |
| `ExposureMin`, `ExposureMax` | 1 ms and one hour |
| `HasShutter` | False |
| `StartExposure` | Renders the frame and keeps it, whatever `Light` asks: the camera has no shutter, and ASCOM has a camera whose `HasShutter` is false ignore `Light`. Refused for a duration outside `ExposureMin` to `ExposureMax`, while an exposure is in progress or the last one reads out, and for a region that leaves the binned sensor. A frame scripted never to come holds no start up. A start that fails as scripted drops the last frame |
| `ImageReady` | True from `camera.readout` after the exposure's end until the next `StartExposure` |
| `ImageArray` | The frame as 16-bit values, the region cut from the binned sensor |
| `AbortExposure` | Drops the exposure in progress or reading out, or one whose image never comes, and does nothing when the camera is idle. With `camera.can_abort_exposure` false it is refused with `NOT_IMPLEMENTED` |
| `CameraState` | `Exposing` until the exposure's end, `Reading` until `ImageReady`, `Idle` otherwise. A frame scripted never to come reads `Reading` until an abort or the next start, as a download that never finishes |

A camera that is not connected answers every Camera member this table
lists with `NOT_CONNECTED`; the members it leaves to the Alpaca
library's defaults answer as those do. A connect starts it at the full frame at bin 1, with no
frame.

## The mount

| Member | Behaviour |
|---|---|
| `CanPulseGuide` | `mount.can_pulse_guide`, which a scenario can change |
| `Tracking` | The simulated mount's. Writing it turns tracking on or off; turning it on while parked is refused with `INVALID_WHILE_PARKED` |
| `Slewing`, `AtPark` | The simulated mount's |
| `Park`, `Unpark` | Park at once, and unpark with tracking off, as the model does |
| `SideOfPier` | `pierEast` or `pierWest`. With `mount.reports_pier_side` false it is `pierUnknown` |
| `RightAscension`, `Declination` | Where the mount points: `mount.right_ascension_hours` and the simulated declination at the start, moved by the pointing. A slew moves both, but the simulated mount keeps the declination it started at for the scale of its RA axis, as `guide-simulator` does: a scenario that calibrates or guides at another declination starts devices configured for it |
| `SiderealTime` | `mount.right_ascension_hours` at the start, so the mount points at the meridian, advancing at the sidereal rate |
| `Altitude`, `Azimuth` | `mount.altitude_deg` and `mount.azimuth_deg`, fixed: the guider reads them only for its guide log |
| `GuideRateRightAscension`, `GuideRateDeclination` | The simulated guide rates in degrees a second. With `mount.reports_guide_rates` false both answer `NOT_IMPLEMENTED` |
| `PulseGuide` | Starts the pulse on the simulated mount. Refused while `CanPulseGuide` is false (`NOT_IMPLEMENTED`), while parked (`INVALID_WHILE_PARKED`), and while slewing or while a pulse on the same axis is in progress (`INVALID_OPERATION`) |
| `IsPulseGuiding` | Whether a pulse on either axis is in progress |

A mount that is not connected answers every Telescope member this table
lists with `NOT_CONNECTED`; the members it leaves to the Alpaca library's
defaults answer as those do. The mount slews only when a scenario slews it: it has no
Alpaca slew members.

## What a scenario scripts

`SimDevices`' methods change the devices while they run and read back
what they were asked:

- **Connections.** `set_connected` sets a device's `Connected`, as `rp`
  sets it on a rig. A client can write it too.
- **A server that stops answering.** `set_reachable(device, false)` makes
  every request to that device's server, its device list included,
  answer `503 Service Unavailable` with no Alpaca body, until it is set
  back.
- **Failed frames.** `fail_frames` makes exposures fail, for a count or
  until `clear_frame_faults`, in one of three ways: `StartExposure`
  answers an error; the frame never becomes ready; or `ImageArray`
  answers a frame one pixel narrower than the region asked for.
- **A camera that comes back changed.** `set_pixel_size` changes the
  pixel size the camera reports, as a camera that comes back from its
  driver with another sensor does.
- **A covered camera.** `set_covered` covers or uncovers the simulated
  sensor ([guide-simulator.md § The image](guide-simulator.md#the-image)):
  a frame started while it is covered is a dark, and one started while
  it is uncovered is lit, whatever `Light` asked for: a camera with no
  shutter takes its darks covered.
- **The mount.** `slew` moves the pointing over a duration and ends on a
  pier side; `park`, `set_tracking` and `set_can_pulse_guide` change
  what the mount check reads; `set_rate_factors` makes pulses move the
  mount less, or the wrong way; `set_pulses_stuck` keeps `IsPulseGuiding`
  true from the next pulse the mount accepts, past its end, until it is
  released.
- **What was asked.** `pulses` lists every pulse the mount accepted, with
  its direction, its duration and the simulated time it started.
  `exposures` lists every exposure the camera started, with its
  duration, binning, region, gain, offset and readout mode, the `Light` it was
  started with, and the truth of its frame, in the simulated sensor's pixels: unbinned and over the full
  sensor, whatever the binning and the region the frame was served at.
  A scenario pairs the frames the guider measured with their truths by
  the records' order: a camera that loops starts its next exposure as
  soon as it has fetched a frame, before anything the guider reports
  shows that frame. `last_truth` is the truth of the latest exposure,
  measured or not. `aborts` counts the `AbortExposure` calls the
  connected camera received, refused ones included. `hot_pixels` lists
  where the simulated sensor's hot pixels lie, unbinned.

## Testing

The crate's tests start the devices and drive them through the Alpaca
client, as the guider does: each device's listing and `UniqueID`, the
refusals of a device that is not connected, an exposure from start to
image, an image that waits out the readout, an abort that leaves nothing
behind, binning and the region, a covered camera's darks, a
pulse that moves the stars its way in the next frame and lasts its length
on the wall clock, the mount check's reads after a park and a slew, and
each scripted fault. A reading that holds only while an exposure, a pulse
or a slew lasts is taken in one of several seconds, so that a slow
runner does not outlast it.

## Consumers

The `guider` service's BDD scenarios, as
[guider.md § Testing](../services/guider.md#testing) designs them, and
`rp`'s `guider_service.feature`, which runs the `guider` binary against
these devices with `rp` as their client
([rp.md § BDD Tests](../services/rp.md#bdd-tests-cucumber)).
