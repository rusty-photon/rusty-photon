# Skill: taking sky flats

## When to Read This

- Before configuring `sky_flat.json` runs on a rig, as runs of a night or
  through `POST /runs`
- On a rig with no flat panel, where flats of the twilight sky are the
  flats
- Before judging whether a set of sky flats is good enough to calibrate
  lights with

What `sky_flat.json` does, step by step, is specified in
[session-runner.md § `sky_flat.json`](../services/session-runner.md#sky_flatjson-the-twilight-adaptation-document).
This skill is how to set its runs up so that the flats are worth taking,
and how to tell whether they are. The numbers below were measured on
rig2: a 106 mm f/5 refractor (530 mm) with a QHY600M, a field of 3.9° ×
2.6°, at latitude 31.5° N, on three evenings at the end of December
2026, in the camera's High Gain Mode at gain 56 and offset 30. Another
rig, site or season shifts them; the shape of what follows holds.

## What sky flats get right, and what they get wrong

- **Small scale: right, where no dust has moved.** Dust shadows and the
  response at the scale of 8 × 8-pixel blocks in a median of 15 sky
  flats match a panel master taken the same night to the noise (0.05%
  rms), except for dust that moved between the two sets (**Dust
  moves**, below); the response of single pixels has not been compared.
  Stars do not survive:
  `sky_flat.json` turns tracking off, the stars trail, and the median of
  15 frames rejects them.
- **Large scale: the twilight sky is not flat.** At the zenith it is
  brighter toward the sunset; further east it is brighter toward the
  eastern horizon. Across rig2's 3.9° field the zenith flats are 1.7–3.3%
  brighter on the west edge than the panel flats. That gradient lands on
  every light the flats calibrate, so where to point matters more than
  anything else in this skill (**Where to point**, below).
- **Vignetting shape: the sky and a panel disagree.** Light from the sky
  arrives from infinity; a panel lights the aperture from a few
  centimetres. On rig2 the two vignetting profiles differ by up to about
  1% from centre to corner, by filter: R −1.0 to −1.3%, G +0.8%, O
  +0.7%, B +0.4%, S and H −0.1 to −0.5%, the same at every pointing.
  Flats alone cannot say which profile is right; lights can (**Judging
  the flats**, below).
- **Dust moves.** Dust shadows of about 0.4% appear and disappear on
  rig2's H filter between nights, and within a night, between the
  evening's sky flats and panel flats taken an hour later. Sky flats,
  like panel flats, calibrate the lights of their own night.

## When: the twilight window

The sky dims by a large factor per degree the Sun sinks, so each kind of
filter has a window of a few degrees of solar altitude. At dusk the
filters that pass the least light come first: narrowband, then
broadband.

Where rig2's runs took them (the narrowband exposures were still far
from a 30 s ceiling at +0.4°, so that window runs on below it):

| Filters (rig2, HGM g56/o30, 50% of max ADU) | Sun altitude | Exposure |
|---|---|---|
| S, H (narrowband) | +3.4° → +0.4° | 1.7 → 2.5 s |
| O (narrowband) | +2.8° → +0.4° | 0.6 → 1.0 s |
| R, G, B (broadband) | −2.9° → −6.3° | 0.5 s at the start, 23 s at the end |

- **Start before civil dusk.** A night starts its session at civil dusk
  (the Sun at −6°) plus `night.dusk_offset`, so sky flats need a negative
  offset. On rig2 in December the first frame came at a solar altitude
  of +3.4° with `-55m`, where the roof opening two minutes after dusk
  set the start, and at +2.0° with `-45m`, the roof open by then;
  either suits narrowband. The Sun sinks 11.3° an hour at the solstices
  and 12.8° at the equinoxes at that latitude, so an offset in minutes
  lands up to about a degree higher in spring and autumn.
- **The roof decides.** A session starts only once the roof reads safe.
  Starfront opened rig2's roof at 23:11–23:15 UTC on every clear
  December evening, about 20 minutes before sunset. A roof that opens
  after dark leaves no window: the run's first frame at the ceiling is
  too dark, and `sky_flat.json` ends at once with an empty report.
- **Dusk ends the window; the document notices.** A frame at
  `max_exposure_duration` that is still too dark ends the run with a
  partial report. On rig2 at a 30 s ceiling that comes at a solar
  altitude near −7°, so broadband flats need to be taken by about −6°.
- **Dawn reverses the order.** `dawn: true` swaps the window's two
  reactions, and the filters needing the least light come first:
  broadband, then narrowband. rig2 has taken no dawn flats.

## Where to point

`ra_offset_hours` moves the pointing east of the zenith along the
site's parallel (the declination stays at `site_latitude_degrees`). The
angle from the zenith is about `15° × ra_offset_hours × cos(latitude)`:
at 31.5° N, 0.5 h is 6.4° and 1.0 h is 12.8°, both close to due east
(azimuth 86–88°). A negative offset moves it west.

How far each pointing is from flat, on rig2 on one evening, as the
gradient of the sky flats against the same night's panel flats, edge to
edge across the 3.9° field:

| Filter | Zenith | 6.4° E | 12.8° E | Mean of zenith and 12.8° E |
|---|---|---|---|---|
| S | 3.3% W | 1.4% | 1.7% E | 1.3% |
| H | 2.5% W | 0.6% | 1.9% E | 0.5% |
| O | 2.1% W | 1.2% | 2.5% E | 1.1% |
| R | 3.3% W | 1.5% W | 0.3% | 1.6% |
| G | 1.8% W | 0.3% | 1.1% E | 0.4% |
| B | 1.8% W | 0.4% | not taken | — |

- **The gradient flips between the zenith and 13° east**, so the flattest
  pointing lies between them. At dusk in December at 31.5° N it is about
  6° east (`ra_offset_hours` 0.5): G, B and H come within 0.6% of the
  panel, and S, O and R within 1.5%. R's remainder still points west,
  toward the sunset, so R would be flatter further east; S's and O's
  point north, which neither the sunset nor the eastern horizon
  explains, so part of it may be the panel's.
- **Averaging two pointings that bracket the flattest one does as
  well.** The mean of a zenith master and a 12.8° east master leaves the
  same gradient as the 6.4° east master, to a tenth of a percent, filter
  by filter. It costs a second set of runs, and it keeps working when the
  flattest point moves.
- **The flattest point moves with the season.** At 31.5° N the Sun sets
  at azimuth 242° in December and 298° in June, so the point opposite it
  swings between 62° and 118°. `ra_offset_hours` always aims along the
  east–west line through the zenith, so a single offset is flattest in
  one season only. Bracketing pointings, or a check against a reference
  each season, keeps the flats honest the year round.
- **At dawn the Sun is in the east**: point west of the zenith, with a
  negative offset.
- **A wider field sees more gradient.** The zenith gradient on rig2 is
  0.45–0.85% per degree; a field a third as wide sees a third of it.

## Setting the runs up

**A frame at the ceiling ends the whole run.** A run's filters share one
twilight window: the first frame at the ceiling that is still too dark
ends the run, later filters included, on the reasoning that later
filters only get darker. That holds only for filters that pass about as
much light as each other. At dusk the filter that needs the most light
comes first (on rig2: S, then H, then O; the three broadband filters
need about the same), and last at dawn. So the filter that meets the
ceiling is the one passing the least light, and every filter after it
passes more and would still be in band.

- **Narrowband and broadband are separate runs.** Broadband passes tens
  of times more light; a narrowband frame at the ceiling would end the
  broadband filters too.
- **A run starts early enough that each filter finishes before its
  ceiling.** On rig2 O passes about two and a half times the light of S
  and H, so an S that meets the ceiling costs the run its O flats as
  well. A narrowband run that starts at a solar altitude of +2° or
  higher takes S, H and O at 2.5 s or less, far from a 30 s ceiling.

**A wait for the Sun between the two runs** keeps the broadband run from
spending its start at the exposure floor while the sky dims. Each wait
at the floor is a pass of the frame loop and a discarded frame, and it
counts against the filter's attempt budget. On rig2 the broadband
filters come into the band at the 0.5 s floor at a solar altitude of
about −2.8°, some 28 minutes after a narrowband run that starts at
+3.4° has ended. The wait is a document of its own that reads rp's
`get_sun_position` until the Sun has sunk to an altitude, so it follows
the sky, not the clock: a roof that opens late shortens it, and a run
that resumes after a safety pause or a restart, which starts again from
its document's root, reads the Sun again rather than waiting out a fixed
time anew. An operator's own documents live in a directory of their own
and are named by absolute path:

```json
{
  "version": 1,
  "name": "wait-for-sun",
  "description": "Waits between two of the night's runs until the Sun has sunk to altitude_degrees, reading rp's get_sun_position every poll.",
  "estimated_duration": "30m",
  "max_duration": "2h",
  "parameters": {
    "altitude_degrees": { "type": "number", "required": true },
    "poll": { "type": "duration", "default": "30s" }
  },
  "root": {
    "sequence": [
      { "tool": "get_sun_position", "args": {} },
      { "set": { "session.sun_altitude": "result.altitude_degrees" } },
      {
        "repeat": { "while": "session.sun_altitude > params.altitude_degrees", "max_iterations": 240 },
        "body": [
          { "wait": { "duration": { "$expr": "params.poll" } } },
          { "tool": "get_sun_position", "args": {} },
          { "set": { "session.sun_altitude": "result.altitude_degrees" } }
        ]
      }
    ]
  }
}
```

Saved as `wait_for_sun.json`, it passes the document schema, and run
against a scripted Sun it polls until the altitude is passed. rig2's
measurements were taken with fixed-length waits instead.

**The parameters:**

- `binning`, `readout_mode`, `gain` and `offset`: those of the lights the
  flats calibrate. A night whose lights used several settings takes one
  set of runs per setting.
- `site_latitude_degrees`: the site's latitude, the zenith's declination.
- `ra_offset_hours`: **Where to point**, above.
- `min_exposure_duration` / `max_exposure_duration`: the floor bounds
  how early in the dimming sky a filter can start, and the ceiling how
  late it can go on. rig2 runs `500ms` and `30s`; an untracked 30 s frame
  trails its stars, which the median rejects.
- `max_extra_attempts`: frames out of band, waits at the floor included,
  that a filter may spend beyond its count before the run ends. rig2
  runs `60`, which leaves room for a run that starts while the sky is
  still too bright.
- `target_adu_fraction` / `tolerance`: the defaults, half of `max_adu`
  ± 10%, keep the flats well clear of saturation and of the noise floor.
- `filters`: 15 frames per filter is enough for a median that rejects
  the trailed stars; more cost window time the later filters need.

A night block for one setting, pointing 6° east, with the night's lights
after it:

```json
"night": {
  "dusk_offset": "-55m",
  "runs": [
    { "workflow": "sky_flat",
      "params": { "train_id": "main",
                  "filters": [ { "name": "S", "count": 15 }, { "name": "H", "count": 15 }, { "name": "O", "count": 15 } ],
                  "binning": "1x1", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30,
                  "site_latitude_degrees": 31.5475, "ra_offset_hours": 0.5,
                  "min_exposure_duration": "500ms", "max_exposure_duration": "30s",
                  "max_extra_attempts": 60 } },
    { "workflow": "C:\\ProgramData\\rusty-photon\\session-runner\\workflows\\wait_for_sun.json",
      "params": { "altitude_degrees": -2.5 } },
    { "workflow": "sky_flat",
      "params": { "train_id": "main",
                  "filters": [ { "name": "R", "count": 15 }, { "name": "G", "count": 15 }, { "name": "B", "count": 15 } ],
                  "binning": "1x1", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30,
                  "site_latitude_degrees": 31.5475, "ra_offset_hours": 0.5,
                  "min_exposure_duration": "500ms", "max_exposure_duration": "30s",
                  "max_extra_attempts": 60 } },
    { "workflow": "deep_sky", "params": { "train_id": "main" } }
  ]
}
```

To bracket instead, give each kind of filter two runs, one at
`ra_offset_hours` 0 and one at 1.0, and average the two masters. On rig2
three narrowband runs fit between sun +3.4° and +0.4°, and three
broadband runs between −2.9° and −6.3°, the last of them cut short.

The night passes each run its date in the `night` parameter, so the
runs leave the camera cooling for the runs after them, and each run
closes the train's cover when it ends; the next run that needs the sky
opens it again. **A train with no cover calibrator** skips both: the
cover steps read no calibrator and do nothing, and the flats are taken
the same way.

Before a night block goes live, run the installed session-runner's
`doctor --config <file>` on it. It judges the file as a start would:
each run's document resolves, and its parameters bind to the
declarations of the document the rig has installed, which can differ
from the one in the worktree.

## Where the frames land

`sky_flat.json` names no frame type, so `rp` writes each sky flat to the
root of its data directory as `<uuid8>.fits`, with a sidecar whose
`light_source` is `sky`. Out-of-band frames are written too; a frame
whose median lies outside the run's band is not part of the plan's
count. On rig2 a full-resolution frame is 122 MB, and its uplink falls
to about 1 MB/s at night: average the frames into 8 × 8-pixel blocks on
the rig before moving them, which keeps everything this skill measures.

## Judging the flats

The method needs nothing beyond numpy and a FITS reader:

1. Keep the frames whose raw median lies inside the run's band,
   `target_adu_fraction` × `max_adu` × (1 ± `tolerance`): the frames the
   run counted.
2. Subtract a master bias at the flats' settings, average each frame
   into 8 × 8-pixel blocks, and divide each by its median.
3. Median-combine each filter's frames into a master.
4. **Repeatability:** a master of the even frames divided by one of the
   odd frames. On rig2 it is flat to 0.05% at large scale, as panel
   flats are. More than that means a frame the median did not reject.
5. **Against a reference:** divide the master by a reference master,
   normalize, average into 64-pixel blocks and fit a plane and a radial
   term. The plane's change across the field is the gradient; the radial
   term is the vignetting difference. A high-pass of the ratio shows
   dust shadows that differ.

The reference, by what the rig has:

- **A flat panel:** its master from the same night. rig2's panel masters
  agree from one night to the next to 0.01–0.17% at large scale, so a
  difference above that is real rather than noise. A panel that repeats
  is not thereby right, though: which of the two flats a difference
  belongs to is for the lights to say.
- **No panel:** a second pointing, or the same pointing on another
  evening. Two pointings whose gradients point opposite ways bracket the
  flattest one; their average is the master.
- **Either way, the lights decide the vignetting.** Calibrate moonless
  lights with each candidate master and compare how flat their
  backgrounds are once the sky's own gradient is removed. Flats cannot
  settle a disagreement between two kinds of flat; lights can.

**Good enough** depends on the lights. A flat's error multiplies
everything in the frame: a background extraction removes a planar
gradient from the sky background, but not from a target's own light,
and removes neither a radial error nor a dust shadow. For faint targets
on a bright sky the background dominates and a planar error of a
percent is mostly taken out; for bright targets it is not. On rig2, 6°
east at dusk in December gives G, B and H within 0.6% of the panel, S,
O and R within 1.5%, and the small scale to the noise wherever no dust
moved between the sets.
