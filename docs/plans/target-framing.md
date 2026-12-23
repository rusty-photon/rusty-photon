# Plan: framing targets on the sky, and mosaics

**Status: design merged; F1 to F5 done; F6 in progress; D16–D18 (a
mosaic's panels keep their frames as its grid grows) in review as F7's
design.**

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
| D6 | Where the survey image comes from | A frame from a `sky-survey-camera` instance configured with optics wider than the imaging train, which `ui-htmx` points at the target and exposes; the repo's survey client, its cache and its cutout geometry stay in that service, so `ui-htmx` duplicates none of them. The stretch to a displayable image is `polar-align`'s preview renderer, moved into a shared crate (owner, 2026-12-20) |
| D7 | The drag | One hand-written script, `framing.js`, embedded like the htmx bundle: it moves the frame under the pointer and posts the offset in pixels; the BFF does every projection, in Rust, so the script holds no astronomy (proposed) |
| D8 | Moving a target that has frames | Allowed: the frames stay the target's and keep counting. The framing view says how many there are and how much of the new field they share; the operator decides (proposed) |
| D9 | Menus where `rp` knows the choices | Filter from the filter roster; binning from the imaging cameras' largest binning, which `rp` records as it records readout modes; exposure from the durations the store's goals use, with **Other…** for a new one; the camera's readout mode, gain and offset as one menu of the combinations the store's goals use, with **Custom…** opening the three (proposed) |
| D10 | The field the frame is drawn with | The train's field from its focal length and its camera's sensor size and pixel size. `rp` records the camera's sensor geometry in its configuration as it records readout modes, so the field is known while the camera is powered down (proposed) |
| D11 | Panel identity | A panel's slug is its target's slug, `--p` and its number (`andromeda-m31--p1`). The shape is reserved: slug allocation suffixes a base that ends in `--p` and digits, so no target's slug is ever a panel's (proposed). D16 replaces the numbering: each panel keeps its number as the grid grows |
| D12 | Turning a target that has frames into a mosaic, or a mosaic with frames back into a single frame | Refused by `rp`; the framing view offers it as a new target beside the original, with the original's goals, overrides and active state, and pauses an active original, so no frame stops counting (proposed). D17 replaces the refusal where `rp` moves the target's frames into the anchor panel's slug: a single frame the handles grow, and back, a mosaic shrunk to its anchor panel |
| D13 | How `get_next_target` names its target | `target` carries `slug` and `display_name`, in place of the `name` that holds the slug today; `deep_sky.json` reads `result.target.slug`. A breaking change, without a shim (pre-1.0), made on its own before mosaics (owner, 2026-12-20) |
| D14 | How the framing view shapes a mosaic's grid | A **+** on each side of the frame or grid adds a column (left, right) or row (top, bottom) there, and a **−** beside it takes that side's away; the bar names the grid as text and offers no menu of grids. The centre moves half a step toward a **+** and away from a **−**, so the panels already placed keep their place on the sky. A **+** on a single frame makes a 2 × 1 or 1 × 2 mosaic, and a **−** that leaves one panel makes a single frame where that panel was (owner, 2026-12-22). D18 replaces the half step for a mosaic with an anchor panel, laid out round it so no press moves the centre |
| D15 | What the goals editor says about an edit, and where the camera settings are | A chip's bar is `rp`'s good frames against the count on the page; a chip that differs from the goal `rp` holds is marked not saved, one `rp` holds none of new, not saved, and the goals card says **Unsaved changes**, with a **Save** of its own, while the goals on the page differ from `rp`'s, since **Done** keeps an edit on the page and only **Save** writes it. The editor row shows the readout mode, gain and offset as fields of their own; the store's combinations stay as **Settings in use**, a quick fill of the three, in place of D9's one menu with **Custom…** (owner, 2026-12-22) |
| D16 | A mosaic's panels as its grid grows | Any growth keeps every panel's frames: a panel keeps its number, and so its slug and its frames, wherever its cell falls in the grown grid, and a new panel takes a number above every one the grid holds. The `mosaic` block records each cell's number (`numbers`, along each row and then down); a block without it numbers its cells in order. A **−** on a panel that has frames stays refused, as does a new train while any panel has frames (owner, 2026-12-22, choosing any growth over the first step alone, after rp refused to make a mosaic of a target with 121 frames) |
| D17 | A target's own frames in a mosaic | A single frame grown into a mosaic keeps its frame as the **anchor panel** (`anchor`), at the target's centre, and `rp` moves the target's frames into that panel's slug as it writes the grid: each frame and the files beside it, such as the plate solver's `.ini` and `.wcs`, renamed as the naming patterns render the panel's slug, the sidecars keeping what they record. The move is journalled so one that fails or is cut short is undone or finished and never leaves frames split, and runs under the target's lock, which captures and their follow-ups take too. A mosaic shrunk to its anchor panel moves them back and is the single target again. Every panel's slug stays `--p` and its number, so `rp`'s tools keep their meaning, but for one: a `capture` that names a mosaic's own slug is taken as its anchor panel's, so a night's run that chose the target before it grew goes on imaging where it pointed. A target with frames made a mosaic without an anchor panel, as **Mosaic** draws one round it, stays refused, with D12's new target as the way round (owner, 2026-12-22, choosing that the target's frames become the panel that stays put, and then that `rp` renames them into the panel's folder over keeping the target's folder as that panel's) |
| D18 | Where a mosaic with an anchor panel lies | Round its anchor panel: the anchor panel's centre is the target's centre, the tangent point, and the other panels lie a step apart from it, so growing the grid moves neither the target's centre nor the anchor panel, and the anchor panel's frames, before and after, are taken at one pointing. A mosaic without one keeps its grid centred on the target, as D14's half step moves it (proposed: it removes the 2.5′ drift D14's half step gives kept panels at M 31) |

## Stages

| # | Stage | Status |
|---|-------|--------|
| F0 | This design: the plan, `ui-htmx.md`, `rp.md` and `rp-targets.md` | In review |
| F1 | `rp`: the recorded camera facts (sensor size, pixel size, largest binning) beside `readout_modes`, the binning check on `add_target` and `set_goals`, and `get_target_context`'s top-level `binnings` and each train's `rotator_id` and `field_of_view_degrees` | Done (#2296) |
| F1b | `rp` and `session-runner`: `get_next_target`'s `target` carries `slug` and `display_name` (D13), `deep_sky.json` reads `result.target.slug`, and the docs and BDD steps that read `target.name` move with it | Done (#2298) |
| F2 | `sky-survey-camera`'s `GET /sky-survey/optics`; `polar-align`'s preview stretch moved into a shared crate; `ui-htmx`: the survey camera client and its `survey_camera` configuration, the review page's thumbnail with the frame, and the goal chips with their menus and progress. First, a frame of a known field from `sky-survey-camera` at rotation 0 confirms its orientation (north up, east left) | Done (#2300, #2302, #2306, #2307) |
| F3 | `ui-htmx`: the framing view: `framing.js`, the readout route, and saving a move through `update_target` | Done (#2308) |
| F4 | `rp`: mosaics: the `mosaic` block in the store and on `add_target`/`update_target`, panel slugs on `capture`, `record_exposure` and the progress tools, per-panel progress, and the planner's mosaic forecast and blocks | Done (#2309) |
| F5 | `ui-htmx`: the framing view's mosaic mode, the inbox's mosaic rows, and a mosaic as a new target (D12) | Done (#2310) |
| F6 | rig2: a `sky-survey-camera` instance installed and configured with wide optics (1200 × 800 px of 10 µm at 43 mm: 16.0° × 10.7°) as the BFF's `survey_camera`, the survey image on the review page, and a first mosaic imaged over a night, each panel given its block | In progress: the `sky-survey-camera` instance and the survey image on the review page are live on rig2; the first mosaic over a night is still to come |
| F7 | `rp` and `rp-targets`: the block's `numbers` and `anchor` (D16, D17), `Mosaic::panels` laying a mosaic with an anchor panel out round it (D18), the journalled move of a target's frames into its anchor panel's slug and back under the target's lock, a `capture` of a mosaic's own slug taken as its anchor panel's, each panel's `light_frames` on `get_target`, and the writes that keep panels' frames and their places and refuse those that would strand them; `validate_plan` by the same rules | Designed (this design is in review) |
| F8 | `ui-htmx`: the handles grow a single frame into a mosaic round its anchor panel, keep the panels' numbers and send them with `anchor` on **Apply**, number each panel by its own, say in the readout that **Apply** moves the target's frames, and draw no **−** rp would refuse | Designed |
| F9 | rig2: the California Nebula (`j0401p3627`, 121 Light frames with their sidecars and plate solutions) grown into a mosaic round its frame, its frames moved into `j0401p3627--p1`, imaged over a night, panel 1's progress counting the 121 | Designed |
