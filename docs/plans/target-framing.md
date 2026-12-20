# Plan: framing targets on the sky, and mosaics

**Status: design in review; no stage started.**

## Goal

A target's review page in `ui-htmx` shows the target on the sky: a
survey image wider than the imaging camera's field, with the camera's
frame drawn on it at the angle the camera sits at. From it the operator
moves the target until the frame holds what they want, once per target,
and can turn the target into a mosaic of panels. The acquisition goals
become compact and are edited through menus wherever `rp` knows the
choices, as the readout mode already is.

The design is in [`ui-htmx.md` § The review page](../services/ui-htmx.md#the-review-page-get-targetsslug),
[`rp.md` § Mosaics](../services/rp.md#mosaics) and
[`rp-targets.md` § Data Model](../crates/rp-targets.md#data-model).

## Where rig2 stands

- The imaging train `main` is a 106 mm aperture at 530 mm with the
  QHY600M: 9576 × 6384 px of 3.76 µm, 1.463″ per pixel, a field of
  3.89° × 2.59°. It has no rotator.
- The camera's angle, from the WCS of 14 solved light frames of 7
  targets taken 2026-12-14 to 2026-12-20: the sensor's long axis lies at
  a position angle of 81.3°–81.9° east of north, so the frame sits at
  351.5° (the same rectangle as 171.5°), within ±0.2° on either side of
  the pier. Before 2026-12-15 it sat at about 355°; the optics were
  tightened between. `main`'s `default_position_angle_degrees` is 351.5
  since 2026-12-20 (backup `rp.json.bak-train-pa-20261220-135719`).
- ASTAP's `rotation_deg` in the frames' `wcs` section is the negative
  of the position angle: +8.3° on the west side of the pier and −171.4°
  on the east for a frame at 351.7°. rig2's FITS rows run top down, so
  its solutions are mirrored (the CD matrix's determinant is positive).
- rig2's filter wheel carries L, R, G, B, H, S and O; its goals use the
  readout mode `PhotoGraphic DSO 16BIT` at gain 30, offset 30, and
  `High Gain Mode 16BIT` at gain 56.

## Decisions

| # | Question | Decision |
|---|----------|----------|
| D1 | The review page's layout | The page keeps its width and shows a thumbnail of the survey image with the frame on it; **Frame…** opens a full-screen framing view where the operator drags the frame, then applies or cancels. Framing is done once per target, so the page stays compact and the framing view has the whole screen (owner, 2026-12-20) |
| D2 | The goals editor | Each goal rests as a chip (`L 100 × 1m · 62/100`); pressing a chip opens it in place as an editor row of menus (owner, 2026-12-20) |
| D3 | The angle the frame is drawn at | The imaging train's `default_position_angle_degrees`, the camera's fixed angle as configured, not one read from solved frames. A train with a rotator draws the target's effective angle (owner, 2026-12-20; rig2 seeded with 351.5°) |
| D4 | Where a mosaic lives | On its target: a `mosaic` block (train, columns, rows, overlap), from which `rp` derives each panel's centre at read time from the target's centre and the train's angle and field. One set of goals serves every panel; moving the target moves the mosaic (owner, 2026-12-20) |
| D5 | How the planner images a mosaic's panels | The planner forecasts the time it will give the mosaic tonight and divides it evenly among the panels still short of their goals, one block per panel, the least advanced first, so the panels advance together night by night (owner, 2026-12-20) |
| D6 | Where the survey image comes from | `ui-htmx` fetches a cutout from the CDS HiPS-to-image service (`hips2fits`, DSS2 colour by default), caches it on disk, and serves it to the browser. The browser talks only to the BFF, and the sky does not change, so each target's image is fetched once. Configurable, and off by `survey.enabled: false` (proposed) |
| D7 | The drag | One hand-written script, `framing.js`, embedded like the htmx bundle: it moves the frame under the pointer and posts the offset in pixels; the BFF does every projection, in Rust, so the script holds no astronomy (proposed) |
| D8 | Moving a target that has frames | Allowed: the frames stay the target's and keep counting. The framing view says how many there are and how much of the new field they share; the operator decides (proposed) |
| D9 | Menus where `rp` knows the choices | Filter from the filter roster; binning from the imaging cameras' largest binning, which `rp` records as it records readout modes; exposure from the durations the store's goals use, with **Other…** for a new one; the camera's readout mode, gain and offset as one menu of the combinations the store's goals use, with **Custom…** opening the three (proposed) |
| D10 | The field the frame is drawn with | The train's field from its focal length and its camera's sensor size and pixel size. `rp` records the camera's sensor geometry in its configuration as it records readout modes, so the field is known while the camera is powered down (proposed) |
| D11 | Panel identity | A panel's slug is its target's slug, `--p` and its number (`andromeda-m31--p1`). The shape is reserved: slug allocation suffixes a base that ends in `--p` and digits, so no target's slug is ever a panel's (proposed) |
| D12 | Turning a target that has frames into a mosaic, or a mosaic with frames back into a single frame | Refused by `rp`; the framing view offers it as a new target beside the original, with the original's goals, overrides and active state, and pauses an active original, so no frame stops counting (proposed) |

## Stages

| # | Stage | Status |
|---|-------|--------|
| F0 | This design: the plan, `ui-htmx.md`, `rp.md` and `rp-targets.md` | In review |
| F1 | `rp`: the recorded camera facts (sensor size, pixel size, largest binning) beside `readout_modes`, and `get_target_context`'s field of view, rotator and binnings per train | Not started |
| F2 | `ui-htmx`: the survey client and cache, the review page's thumbnail with the frame, the goal chips with their menus and progress, and the `survey` configuration | Not started |
| F3 | `ui-htmx`: the framing view: `framing.js`, the readout and overlap routes, and saving a move through `update_target` | Not started |
| F4 | `rp`: mosaics: the `mosaic` block in the store and on `add_target`/`update_target`, panel slugs on `capture`, `record_exposure` and the progress tools, per-panel progress, and the planner's mosaic forecast and blocks | Not started |
| F5 | `ui-htmx`: the framing view's mosaic mode, the inbox's mosaic rows, and a mosaic as a new target (D12) | Not started |
| F6 | rig2: the survey image on the review page, and a first mosaic imaged over a night, each panel given its block | Not started |
