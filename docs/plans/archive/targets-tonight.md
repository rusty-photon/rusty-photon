# Plan: tonight on the targets list

**Status: COMPLETE (archived 2026-12-25).** Decided by the owner on
2026-12-24 (#2354). T1, `rp`'s `get_night` and `exposure_started`'s
`train_id`, `frame_type` and `target`, shipped in #2361; T2, the targets
list's night, Moon marks, live **Imaging now** pill, chips, search and sort,
tonight's order, 10-minute redraw and browser-zone times, shipped in #2366.
D4's proposed CSS animation for the pill's deadline was not used: every
redraw would restart it, so the `/targets/imaging` connection keeps the
deadline instead (ui-htmx.md § Imaging now). The night's bar sits under the
integration ring rather than in a column of its own, which does not fit at
1020 pixels beside the goals' room.

## Goal

The targets list in `ui-htmx` shows each target's night: when it stands
above its altitude floor in the dark, when it transits and how high, how
far the Moon is from it, and when the Moon holds back the goals it has
left. A pill marks the target imaging now, live. The list gains filter
chips, a search and a sort, with tonight's order the default. The
operator sees at a glance what will image tonight, and whether an import
is worth activating now.

The list's rows, thumbnails, goal lines and integration are in
[`ui-htmx.md` § The inbox page](../../services/ui-htmx.md#the-inbox-page-get-targets).
The planner whose rules the night follows is in
[`rp.md` § Dynamic Planner](../../services/rp.md#dynamic-planner), and its
Moon rule in [§ Moon Avoidance](../../services/rp.md#moon-avoidance).

## Decisions

| # | Question | Decision |
|---|----------|----------|
| D1 | Where the list gets each target's night | A new `rp` read, `get_night`. The planner's own rules decide each target's night: its floor (the target's `scheduling.min_altitude_degrees`, then `target_store.default_scheduling`, then `planner.min_altitude_degrees`), darkness (`planner.max_sun_altitude_degrees`) and the Moon rules per filter. The page then shows what the planner will do. `list_targets` stays as its other callers use it, and the UI service, which never reads `rp`'s configuration, keeps no copy of the planner's rules or of the site (owner, 2026-12-24) |
| D2 | What the read carries | For the night: its dark span (sunset, the start and end of darkness, sunrise) and the Moon (its illumination, and when it is up). For each target, pending ones included: its windows above its floor in the dark, every span of the night it stands there, so a target that sets and rises again before dawn has two; its transit (time and altitude); its separation from the Moon, the closest the Moon comes to it while the Moon is up during its windows (during the dark, for a target with none), or none when the Moon is down throughout, which the row reads "☾ down"; and when the Moon holds back its goals. No altitude curve (owner, 2026-12-24) |
| D3 | How the list shows the Moon | Tonight's bar is hatched where the Moon holds back every goal the target still needs, when the planner won't pick it, and each goal held then is marked on its line (owner, 2026-12-24). A goal held for the whole of its target's windows reads "☾ held", and one held for part of them "☾ held to 01:40" or "☾ held from 23:10", for its longest span (owner, 2026-12-24) |
| D4 | Where "Imaging now" comes from | Live, from `rp`'s events through the UI service's stream proxy, as the Activity page listens. The pill moves to a target as `rp` starts a light frame of it, and stays through downloads, dithers and focus runs. It goes when a light frame of another target starts, or after 10 minutes with no light frame. Flats and darks don't move it (owner, 2026-12-24). `exposure_started` names no target today, so it gains the capture's `train_id`, `frame_type` and `target`, as `exposure_complete` carries the first two. The pill lives outside the list the service swaps: the stream's frame for a light frame's start swaps a `<style>` element beside `#targets-page` that shows that target's pill, which every row carries hidden, so a redraw, a chip or a search keeps it. A mosaic's panel (`<slug>--p<n>`, rp.md § Mosaics) shows its mosaic's pill. The pill goes 10 minutes after the frame's end, its start (the envelope's time) plus its `duration`, so a frame longer than 10 minutes keeps it; a frame the stream replays that ended more than 10 minutes ago draws nothing. The stream's connection keeps that deadline and sends an empty `<style>` at it, rebuilding it from rp's history on every connect: a CSS animation would start again with every redraw, which draws each row's pill anew. No script is needed (proposed) |
| D5 | Which night the read describes | The night in progress, or by day the coming one. An optional `night` (`YYYY-MM-DD`, the night date `session-runner` names, as `get_flats_needed` takes) names another; the list always asks for the default (owner, 2026-12-24) |
| D6 | The time zone the list shows times in | The browser's, as `pier-cam`'s page does: the markup carries each time in UTC in a `<time>` element whose `datetime` the page's script reads, so a browser without the script shows UTC (owner, 2026-12-24). The script is `nav.js`, which every page loads (proposed) |
| D7 | How the chips, the search and the sort work | In the UI service. Each chip (**All**, **To review**, **Up tonight**, **Mosaics**, **Complete**), the search and the sort ask for the list again (`/targets?show=…&sort=…&q=…`), swapped in by htmx; the choice stays in the address, so Back to the list and a reload keep it; no new script (owner, 2026-12-24). The address is replaced, not pushed: § Navigation adds no entry for a change that stays on its page, so Back leaves the list rather than walking its past choices, and a pushed entry would come back on Back as htmx's stored snapshot of the page, not drawn afresh. `nav.js`, which keeps each entry's place in the tab in its history state, replaces the address after each swap from the list's `data-nav-address`, as it does when a page loads, and htmx's own history (`hx-push-url`, `hx-replace-url`), which writes over that state, is not used. Every answer that draws the list (a chip, the search, the sort, **Activate**, **Pause**, **Discard** and the redraw) draws it as chosen: each request carries the current `show`, `sort` and `q`, so the address `nav.js` writes from the answer keeps them. The chips, the search and the sort sit above the list, outside what those answers swap, so no answer takes the search field from under the operator (proposed). **Up tonight** keeps the targets with a window tonight and goals left, pending and active alike (owner, 2026-12-24), and an active target with no goals, which `deep_sky` images with its fallback exposure (proposed) |
| D8 | The default order | Tonight's: by when each one's window opens tonight, targets with no window after them, and complete ones last; the target imaging now is not moved, and the live pill marks it where it is. **To review** keeps its own section above. Name is one of the sort's choices (owner, 2026-12-24). The window that counts is the one open at the draw or the next to open, so a target whose windows have all closed goes after those still to come, and the 10-minute redraw moves it down; targets that tie are in name order (proposed) |
| D9 | Keeping the list current | The tonight column, the now mark and the order redraw every 10 minutes while the page is open (owner, 2026-12-24). A confirm dialog blocks the page's script, so the redraw waits for it; the search field sits outside what the redraw swaps (D7), so it needs no wait (proposed) |
| D10 | Delivery | This plan; then `rp`'s read and the event's fields (T1); then the list (T2), each a pull request with its design document and BDD (owner, 2026-12-24) |

## The read (proposed)

`get_night`, ungated, an ephemeris read like `get_target_status`:

```jsonc
// get_night {night?: "YYYY-MM-DD", time?: RFC 3339}
{
  "night": "2026-12-23",
  "sunset": "2026-12-23T23:39:12Z",
  "dark_from": "2026-12-24T01:06:30Z",
  "dark_until": "2026-12-24T12:07:05Z",
  "sunrise": "2026-12-24T13:34:40Z",
  "moon": {
    "illumination_fraction": 0.99,
    "up": [{"from": "2026-12-23T23:15:02Z", "until": "2026-12-24T14:05:41Z"}]
  },
  "targets": [
    {
      "slug": "ngc-1499",
      "floor_degrees": 30.0,
      "windows": [{"from": "2026-12-24T01:06:30Z", "until": "2026-12-24T09:20:00Z"}],
      "transit": {"at": "2026-12-24T04:30:11Z", "altitude_degrees": 85.1},
      // the closest the Moon comes during the windows
      "moon_separation_degrees": 29.2,
      // the parts of the windows when the Moon holds back every goal left
      "moon_held": [],
      // index-aligned with the target's goals
      "goals": [{"moon_held": []}, {"moon_held": [{"from": "…", "until": "…"}]}]
    }
  ]
}
```

- **Windows:** every span of the night when the target stands at or
  above its floor while the Sun is below `planner.max_sun_altitude_degrees`,
  in time order; none for a target that does not reach its floor in the
  dark tonight. The list's bar draws each.
- **A mosaic:** judged at the middle of its grid, as the planner's
  forecast judges it (rp.md § Mosaic Blocks): the target's centre for a
  grid centred on it, the middle of its panels' centres for one laid out
  round an anchor panel. The live planner judges the block's panel at
  its own centre, so a wide mosaic's bar is off by minutes, as the
  planner's lead is (below).
- **A target with no goals:** held by the rule of the caller's
  `fallback_exposure`'s filter, which the read takes as `get_next_target`
  does, or by `default` without one, as the planner judges it (rp.md
  § Moon Avoidance → Which rule a goal takes).
- **The planner's lead:** the windows and the holds are the floor's and
  the Moon's own times. The planner starts a new target no later than
  its exposure plus `planner.acquisition_margin` before either, which
  the bar does not show.
- **A goal the Moon holds:** held at a moment when the Moon is up and
  the target's separation from it is below the separation the goal's
  filter's rule requires then (§ Moon Avoidance), within the target's
  windows. A goal with its frames, a target with all its frames, and a
  target with no window, hold nothing. A target with
  `scheduling.avoid_moon: false` holds nothing.
- **Sampling:** the read samples the night every 5 minutes, as fine as a
  list's bar can show, and reports each span's ends to the sample.

## Stages

| # | Stage | Status |
|---|-------|--------|
| T1 | `rp`: `get_night` (§ Dynamic Planner, its BDD over a pinned time and site), and `exposure_started`'s `train_id`, `frame_type` and `target` (§ Events) | Done |
| T2 | `ui-htmx`: the tonight column, the Moon on the bar and on goal lines, the live **Imaging now** pill, the chips, search and sort, tonight's order, the 10-minute redraw and times in the browser's zone (§ The inbox page), with BDD including `@browser` scenarios for the pill and the zone | Done |
