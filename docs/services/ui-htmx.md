# ui-htmx Service (web BFF)

## Overview

`ui-htmx` is the browser-facing, **server-rendered web UI** over the running
rusty-photon system, in the visual direction of
[`docs/plans/ui-design/mocks/README.md`](../plans/ui-design/mocks/README.md). It
is a **standalone backend-for-frontend (BFF)**: a client of `rp` that holds no
UI logic inside `rp` (`rp.md` tenet 7). The service renders HTML on the server
with [axum] + [Maud] and adds interactivity with [HTMX]; there is no npm, no
WASM, no client-side framework.

It serves three surfaces, one nav:

1. **Activity stream** (`/stream`, also the front page `/`) — the live session
   narrative from the
   [`7-stream-fold.html`](../plans/ui-design/mocks/7-stream-fold.html) mock:
   `rp`'s real-time event stream rendered server-side and pushed to the
   browser over SSE, with the equipment's live connection LEDs in its fold
   panel.
2. **Targets inbox** (`/targets`) — rp's [Target
   Store](rp.md#target-store) as an operator surface: review pending
   (paused) targets — typically planetarium imports
   ([planetarium-bridge.md](planetarium-bridge.md)) — edit their
   acquisition goals and position angle, frame them on the sky or make
   them mosaics, take the goals `exposure-model` recommends for them
   ([Suggest exposures](#suggest-exposures)), and activate them into the planner's rotation or discard
   them. The BFF's **MCP** surface:
   target CRUD is deliberately MCP-only on rp (rp.md Tenet 8), so this
   page drives rp's target tools through
   [`rp-mcp-client`](../decisions/017-standard-mcp-client-construction.md).
3. **Flat training** (`/flats`) — what `calibrator-flats` has learned
   for each optical train with a cover calibrator: the exposure and
   panel brightness of every filter at every binning and set of camera
   settings, each judged against the train's camera, with a delete for
   a record or a group of them. It drives the provider's tools through
   rp's catalog over the same MCP leg
   ([Flat training](#flat-training-flats)).

Configuration is not one of them. Every service configures itself on its own
`/setup` page ([rusty-photon-setup.md](../crates/rusty-photon-setup.md)): the
nav's **Setup** link leads to rp's — the equipment roster and rp's settings,
from which each driver's own pages are linked — and the BFF's own
configuration is edited on its own `/setup` ([Setup page](#setup-page)).

Nor is `pier-cam`'s night time-lapse: `pier-cam` serves its own page
([pier-cam.md § The page](pier-cam.md#the-page)), and the nav carries a
**Pier cam** link to it when the configuration names its address
([`pier_cam`](#configuration)). The browser follows the link; the BFF never
requests that page.

The [`rp` target](#configuration) is **required** — every surface is
rp-backed, so an rp-less BFF has no purpose and a config without the block
fails loudly at load.

**JavaScript (htmx) is required.** The UI does not carry a no-JS fallback: the
targets forms submit via `hx-post` (no `method`/`action`), and the row
affordances are `<button hx-post>` (no `<a href>`), so without htmx loaded the
page renders but is inert. This is deliberate: the UI is **optional** —
rusty-photon runs fully headless — and the genuine recovery path is ssh +
editing the config file; a whole-app no-JS guarantee is also incompatible with
the real-time stream UI. Everything is htmx but two hand-written scripts:
`framing.js`, the drag in the targets inbox's [framing
view](#the-framing-view), moves the frame under the pointer, zooms the
drawing and sends the presses of the frame's handles, and leaves every
sky computation to the BFF; `nav.js` keeps the browser's history to the
pages and shows each time in the browser's zone ([Navigation and the
browser's history](#navigation-and-the-browsers-history)). Direct navigation/refresh still
returns a full styled page (the `HX-Request` full-page-vs-fragment branch is
core htmx, not a no-JS feature). The setup pages are the exception: they are the
shared crate's plain HTML forms, which need no JavaScript.

[axum]: https://github.com/tokio-rs/axum
[Maud]: https://maud.lambda.xyz/
[HTMX]: https://htmx.org/

## Naming and the `ui-*` family

This crate is the first member of a `ui-*` family of UI expressions. The naming
scheme distinguishes UI expressions along two axes — **technology** (for browser
targets) and **target** (for native):

| Crate | Target | Technology | Status |
|-------|--------|------------|--------|
| **`ui-htmx`** | browser | server-rendered HTMX | **this crate** |
| `ui-leptos` | browser | Leptos / WASM | future |
| `ui-ios` | iOS | native | future |
| `ui-android` | Android | native | future |
| `ui-core` | — | shared backend-for-frontend logic | extract when expression #2 lands |

A tech name (`htmx`, `leptos`) implies the browser target; a target name (`ios`,
`android`) implies native delivery. With HTMX the BFF and the frontend are
**fused** — the server renders the HTML directly — so `ui-htmx` is simultaneously
"the web BFF" and "the HTMX frontend". When a second expression appears, the
rp clients and the page models (target/tech-agnostic) are extracted into
`ui-core`; it would be premature with a single consumer today.

## Architecture

```
                 ┌─────────────────────────────────────────────┐
   browser ────► │  ui-htmx  (services/ui-htmx)                 │  server-rendered HTML
   (HTMX)        │                                              │
                 │  main.rs ─► lib.rs (build_router, AppState)   │
                 │      │                                        │
                 │      ├─► pages/stream.rs ──► RpApi ───────────┼──► rp  GET /api/equipment
                 │      ├─► sse_proxy.rs ───► reqwest stream ────┼──► rp  GET /api/events/subscribe
                 │      ├─► pages/targets.rs ► TargetsClient ────┼──► rp  /mcp (target tools)
                 │      │   pages/targets/framing.rs             │
                 │      ├─► pages/flats.rs ──► FlatsClient ──────┼──► rp  /mcp (flats tools)
                 │      ├─► pages/targets/exposures.rs           │
                 │      │         └────────► ExposuresClient ───┼──► rp  /mcp (recommend_exposures)
                 │      ├─► survey_camera.rs ► SurveyCamera ─────┼──► sky-survey-camera (Alpaca + /sky-survey/)
                 │      └─► setup.rs ───────► SetupPages ────────┼──► the BFF's own config file
                 └─────────────────────────────────────────────┘
```

Three thin, independently mockable seams keep the handlers testable without a
live rp (the pattern `sentinel` uses for its Alpaca polling — see
[`sentinel.md`](sentinel.md)):

- **`HttpClient`** (`io.rs`) — `get(url)`. The production impl wraps `reqwest`
  and is built through `rusty_photon_tls::client::build_reqwest_client` so it
  trusts the Rusty Photon CA, with optional HTTP Basic auth. Requests send
  `Connection: close` (no keep-alive pooling): a fresh connection per request
  survives rp restarting between calls, and the reads are low-frequency.
  Mocked with `mockall` for unit tests of the layer above.
- **`RpApi`** (`rp_client.rs`) — `equipment_status()`, the wire mirror of rp's
  `GET /api/equipment` (`rp.md` "REST Endpoints"), which the stream page's LED
  panel renders from.
- **`TargetsClient`** (`targets_client.rs`) — rp's target tools over
  `rp-mcp-client`, one session per request ([Targets inbox](#targets-inbox-targets)).
- **`FlatsClient`** (`flats_client.rs`) — the trains the flat-training
  page lists and `calibrator-flats`' `get_flat_training` and
  `delete_flat_training`, through rp's catalog, one session per request
  ([Flat training](#flat-training-flats)).
- **`ExposuresClient`** (`exposures_client.rs`) — whether rp's catalog
  holds `exposure-model`'s `recommend_exposures`, and the call of it, one
  session per request ([Suggest exposures](#suggest-exposures)).
- **`SurveyCamera`** (`survey_camera.rs`) — `frame(centre, field)`, a
  frame of the configured `sky-survey-camera` instance pointed at a
  target at its optics' own field or a wider one, one at a time ([The
  survey image](#the-survey-image)).

The SSE proxy holds a raw `reqwest` client of its own (the buffered
`HttpClient` seam cannot stream); its unit tests run it against an in-test axum
stub of rp's stream.

## Routes

| Method | Path | Purpose |
|--------|------|---------|
| `GET`  | `/` | `303 See Other` to `/stream`: the activity stream is the front page. |
| `GET`  | `/stream` | The [activity stream](#activity-stream-stream) page. |
| `GET`  | `/stream/events` | The SSE proxy: rp's event stream rendered as HTML fragments (see [SSE proxy](#the-sse-proxy-streamevents)). |
| `GET`  | `/stream/equipment` | Fold-panel equipment-LED fragment; the panel re-fetches it on an htmx timer. |
| `GET`  | `/targets` | The [targets inbox](#targets-inbox-targets): pending targets awaiting review plus the active roster, from rp's `list_targets` MCP tool joined with `get_target_context`'s filter roster, readout modes and train position-angle defaults, and `get_night`'s night of each target. `?show=` (`review`, `tonight`, `mosaics`, `complete`; all without), `&sort=name` (tonight's order without) and `&q=` (a search) choose what it draws. |
| `GET`  | `/targets/imaging` | The targets list's [**Imaging now**](#imaging-now-targetsimaging) stream: rp's light frames' starts and ends as the `<style>` that shows the pill on one target's rows, or none. |
| `GET`  | `/targets/{slug}` | The per-target [review page](#the-review-page-get-targetsslug): the sky with the frame or a mosaic's panels and **Frame…**, the goal chips, and the display name, position angle (blank = inherit) and notes folded in a disclosure; coordinates change only in the framing view. `?framing=new`, which the framing view's **Save as a new target** opens the new target's page with, says the framing was saved as a new target, and with `&paused=<slug>` that the original is paused. |
| `GET`  | `/targets/{slug}/thumbnail` | The targets list's [thumbnail](#the-inbox-page-get-targets) of the target over the survey image; nothing to swap (`HX-Reswap: none`) when the image cannot be had or rp's facts cannot be read. |
| `GET`  | `/targets/{slug}/sky` | [The sky](#the-sky) fragment: the survey image, or a plain field, with the imaging train's frame, or a mosaic's panels, numbered, drawn on it, as SVG. |
| `GET`  | `/targets/{slug}/frame` | The [framing view](#the-framing-view)'s page, a page of its own answered from rp's reads alone, without a survey frame: the bar naming the target and the train, **Cancel**, an **Apply** not yet pressable, and the placeholder that loads the view (`/targets/{slug}/frame/view`) with its loading animation. |
| `GET`  | `/targets/{slug}/frame/view` | The framing view the page loads in its placeholder's place: the survey image with the saved frame, or the saved mosaic's panels, under the ones to move, the form, a mosaic's grid and **Overlap** in the bar, and the handles that add and remove columns and rows, and so make and unmake a mosaic; when rp's facts cannot be read, why, with **Retry**, which asks for it again. |
| `GET`  | `/targets/{slug}/frame/readout` | The framing view's drawing and readout for its form: `dx`, `dy` (image pixels) and the handles' presses (`handles`) folded into `east`, `north` (arcminutes) and the framing, the frame or the mosaic's panels at the new centre through the framing's own `viewBox` or the zoom of it, the centre, the move, the share of the saved field the target's frames keep or that **Apply** moves them, and a mosaic's caption; after a press, the bar's grid, with its panels' numbers and its anchor panel, blank for a single frame, and the zoom when the press makes a mosaic of a single frame or a single frame of a mosaic, out of band; once per page, the slot that takes the [wider survey image](#the-wider-survey-image), out of band, when the drawing first reaches past the survey image; `wider` none of blank, `none`, `asked`, `held` and `failed` is a form it cannot read. A drag, a nudge, a press, a zoom and a change of overlap ask for it. `400` for a form it cannot read. |
| `GET`  | `/targets/{slug}/frame/wider` | The framing view's [wider survey image](#the-wider-survey-image) for its form's view fields: a frame of the survey camera at the saved centre at four times the survey image's field, rendered at the survey image's stretch (`levels`), answered as the slot `#framing-wider` holding it (`wider` at `held`) as `#framing-wider-image`, placed in the survey image's pixels, with the readout asked for again once it is swapped in (`HX-Trigger-After-Swap`); or, when it cannot be had, the slot saying why (`wider` at `failed`), with **Retry** where asking again can help. `400` for a form it cannot read. |
| `GET`  | `/targets/{slug}/frame/exposures` | The [Suggest exposures](#suggest-exposures) panel: the total integration and the ratio across the train's filters to ask for, or why the train has none to give. |
| `GET`  | `/targets/{slug}/frame/exposures/none` | An empty answer, which closes the panel. |
| `POST` | `/targets/{slug}/frame/exposures` | **Suggest**: `recommend_exposures` through `rp`'s catalog for the form's `total` and `parts[<filter>]`; answers the suggestion with the target's goals to keep or drop, or what is missing. Writes no goal. |
| `POST` | `/targets/{slug}/frame/exposures/goals` | **Apply these goals**: `set_goals` with the suggested goals and the goals kept, once `rp` still holds the goals the suggestion was shown beside; answers what the target now has, or why nothing was written. |
| `POST` | `/targets/{slug}/frame` | **Apply**: `update_target` with the new centre and the `mosaic` block of a mosaic, with its panels' numbers and its anchor panel, or an explicit `null` for a mosaic made a single frame; success answers `nav-up` to the review page, a refusal rp's message in the view's banner, with **Save as a new target** where rp names a new target as the way round. |
| `POST` | `/targets/{slug}/frame/new` | **Save as a new target**: `add_target` with the framing and the original's goals and settings, then `update_target {active: false}` for an active original; success answers `nav-replace` with the new target's review page, a failed pause the new target and the still-active original in the banner. |
| `POST` | `/targets/{slug}` | Save the review form: `update_target` (scalar fields, with the position angle's blank ⇒ explicit-`null` mapping) then `set_goals` (full replacement); rp-side validation errors re-render field-level with values preserved. |
| `POST` | `/targets/{slug}/active` | Activate (`active=true` — accept a pending target into the rotation) or pause (`active=false`) via `update_target`; answers the inbox, or with `from=review` the review page. |
| `POST` | `/targets/{slug}/delete` | Discard the target via `delete_target`; answers the inbox, or with `from=review` `nav-up` to the inbox. |
| `GET`  | `/targets/goal-row` | Goal-editor fragment: the editor row of the goal `key` names, from the goals card's fields (a chip opened, or its row drawn again after **Other…** or **Settings in use**), its menus read from `get_target_context` and `list_targets`, with the goals card's unsaved-changes banner out of band; an empty body and the banner for the per-row **Remove** (`remove`); or, without a key, a blank row for **Add goal**. |
| `GET`  | `/targets/goal-chip` | Goal-editor fragment: the chip of the goal `key` names, from the goals card's fields (a row's **Done**), marked when it differs from what rp holds, or an empty body for a row whose every field is empty, each with the goals card's unsaved-changes banner out of band. |
| `GET`  | `/targets/goals-unsaved` | Goal-editor fragment: the goals card's unsaved-changes banner for the card's fields, which an open row asks for a moment after one of its fields changes. |
| `GET`  | `/flats` | The [flat-training page](#flat-training-flats): every optical train with a cover calibrator, from `get_target_context` and `get_train_info`, with its records from `calibrator-flats`' `get_flat_training`, grouped by binning and camera settings. |
| `GET`  | `/flats/train-form` | The training form of the query's `train_id`, filled with the query's `binning`, `readout_mode`, `gain`, `offset` and `filter` (repeated) — what a goal pick and **Retrain** swap in. |
| `POST` | `/flats/train` | Start a training with the form's `train_id`, `binning`, `readout_mode`, `gain`, `offset` and `filter` (repeated), a blank setting `null` ([Training](#training-post-flatstrain)); answers the status card. |
| `GET`  | `/flats/training` | The training's status card: running (asking for itself again every 2 s), finished, or empty when no training has run. |
| `POST` | `/flats/training/cancel` | Cancel the running training; answers the status card. |
| `POST` | `/flats/delete` | Delete a record or a group: `delete_flat_training` with the query's `train_id`, `binning`, `readout_mode`, `gain` and `offset` (a setting the query leaves out is `null`) and, for one record, `filter` (empty for a filterless train's record, which `delete_flat_training` names `null`); answers the refreshed page saying what went, or the provider's refusal. |
| `GET`  | `/setup` | The BFF's own [setup page](#setup-page). |
| `POST` | `/setup` | Save it: accepted only from the page itself (the origin check), validated, persisted; the change takes effect at the next start. |
| `GET`  | `/health` | Liveness; returns `OK`. |
| `GET`  | `/assets/app.css`, `/assets/htmx.min.js`, `/assets/htmx-ext-sse.js`, `/assets/framing.js`, `/assets/nav.js` | Embedded static assets (`include_str!`). The SSE extension ([htmx-ext-sse] 2.2.3, vendored) is loaded only by pages that stream (the activity stream and the targets list), [`framing.js`](#the-framing-script) only by the framing view, and [`nav.js`](#navigation-and-the-browsers-history) by every page the BFF draws but the setup page. |

[htmx-ext-sse]: https://github.com/bigskysoftware/htmx-extensions/tree/main/src/sse

Every page but the setup page and the framing view shares the [`layout`] shell, whose top nav
carries the three surface tabs — **Activity** (`/stream`), **Targets**
(`/targets`), **Flats** (`/flats`) — with the active tab highlighted; **Pier cam**, the link to
`pier-cam`'s page, when the configuration names it; **Setup**, the link to
rp's setup page; **UI settings**, the BFF's own `/setup`; and the mock's
pure-CSS **night-vision toggle** (a page-level red filter preserving dark
adaptation; no JavaScript).

[`layout`]: ../../services/ui-htmx/src/pages/mod.rs

**Pier cam.** The link is `pier_cam.url` with its path ending in `/`, since
the page's own links are relative to it, and it follows the host rule of the
link to rp's setup page ([Setup page](#setup-page)): a loopback host
(`http://127.0.0.1:11134`) is replaced by the host the browser reached the BFF
by. It is a plain link: the browser opens `pier-cam`'s page, and answers
`pier-cam`'s own login there. The BFF never requests the page, so whether
`pier-cam` runs makes no difference to the BFF. A configuration that names no
address draws no link.

## Navigation and the browser's history

The browser's history follows the pages, so **Back** goes where the
operator expects it to. The pages form a tree: the surface tabs
(`/stream`, `/targets`, `/flats`) and the setup page at the top; under
the targets inbox, each target's review page (`/targets/{slug}`); under
a review page, its framing view (`/targets/{slug}/frame`).

- **Going down is a link, and adds an entry.** A tab, **Review** and
  **Frame…** are plain `<a href>` navigations, so Back returns to the
  page they left.
- **Going up leaves no entry behind.** Returning to the page a page
  was opened from goes back one entry when the entry before is that
  page, so the page left is gone from the history and Back from where
  it lands goes where it went before that page was opened: after
  **Cancel** on the framing view, Back from the review page goes to the
  inbox. When the entry before is another page (the page was opened
  from a bookmark, another tab, or a link elsewhere), it replaces the
  current entry with the page it returns to instead. The ways up are the
  framing view's **Cancel**, its **Apply** once rp has saved the
  framing, its link back to the review page when the view cannot be
  drawn, the review page's **Delete** once rp has deleted the target,
  and an error card's **Back to targets**.
- **Going sideways replaces.** **Save as a new target** opens the new
  target's review page in place of the framing view, so Back from it
  goes to the original's review page.
- **A change that stays on its page adds nothing.** **Save**, the goals
  editor's controls, the review page's **Activate** and **Pause** (which
  answer its buttons alone, so what its form holds stays), the
  inbox's **Activate**, **Pause** and **Discard** and the flat-training
  page's **Delete** swap the page's new state in under the address the
  page already has, pushing none, so Back never returns to an older
  state of the same page.
- **A page shown from the history is drawn afresh.** Every HTML answer,
  page or fragment, carries `Cache-Control: no-store`, so no stored copy
  stands in for it, and a page the browser restores from its
  back/forward cache loads again, since a page is the rig's state when
  it was drawn: Back to the inbox after pausing a target on its review
  page shows it paused. Browsers differ on whether `no-store` keeps a
  page out of that cache, and the reload holds either way.

`nav.js`, loaded by the BFF's two shells (the `layout` and the framing
view's; the setup page is the shared crate's own and loads none), does
the client's part:

- It keeps its own record of the tab's history, since a browser tells a
  page neither its place in the tab nor which entry is before it. Each
  entry keeps, in its history state (`navEntry`), its place in the tab
  as the script counts it and the address it was opened from; the tab
  keeps the entry it shows last in its session storage. A new entry is
  one place after the one the tab showed last, opened from its
  referrer. An entry that replaced another, by the script or by a link
  to the address the page already has (which the browser makes a
  replace), takes the replaced entry's record. A reload keeps the
  entry's state, while WebKit names a reloaded page itself as its
  referrer. A tab's first entry, a page opened in a tab of its own
  among them, has no entry before it.
- A page whose banner says something once names the address it is at
  without the query that asked for it (`data-nav-address`: the new
  target's page that **Save as a new target** opens), and the entry
  takes that address, so going back to the page, or reloading it, says
  nothing. An htmx answer whose root names its address the same way
  (the targets list, drawn as its controls choose) puts it in place of
  the entry's after the swap, keeping the entry's record, so a choice
  that stays on its page adds no entry, and Back to the page or a
  reload draws it as chosen. htmx's own history (`hx-push-url`,
  `hx-replace-url`), which writes over the entry's state, is not used.
- Each `<time>` element carrying `datetime` shows the browser's time of
  day (`HH:MM`, 24 hours) in place of its UTC text, and each
  `data-zone` element the browser's zone by its short name ("CST"), on
  the page's load and in every answer htmx swaps in, so a page lists
  its times in the operator's zone, and a browser without the script
  shows them in UTC, saying so.
- A `data-reload` button (**Retry** on the targets' unavailable card)
  loads the page again.
- A page restored from the back/forward cache (`pageshow` with
  `persisted`) loads again, and until it has it carries
  `data-nav-stale`, which dims it: what it shows is the rig as it was.
- A click on a link carrying `data-up` goes up to its `href`. A click
  with a modifier key or another button is left to the browser, which
  opens the link where it is asked to.
- An htmx answer carrying `HX-Trigger: {"nav-up": {"target": "body",
  "value": "<address>"}}` goes up to the address; one naming
  `nav-replace` the same way opens the address in place of the page.
  htmx dispatches the event on the element the answer names, the page's
  body, rather than on the element that asked, so it reaches the script
  even when that element was swapped away while the answer was on its
  way (a **Delete** pressed while a **Pause** that redraws the buttons
  is still answering). Such an answer also carries `HX-Reswap: none`,
  so nothing is swapped into the page it leaves. An address's bytes
  beyond visible ASCII are percent-encoded, so the header carries any
  address.
- Going up goes back (`history.back()`) when the entry is not the tab's
  first and the address it was opened from has the origin and path of
  the one it returns to: the entry before is that page. Anything else
  replaces the entry (`location.replace`).

## Setup page

**rp's page, from the nav.** The **Setup** link is rp's `/setup` at the
address the BFF reads rp by (`rp.base_url`). On the single-box rig that address
is a loopback one (`http://127.0.0.1:11115`), which a browser on the operator's
laptop would follow to itself, so the link keeps rp's scheme and port and, when
rp's host is a loopback address (`127.0.0.1`, `::1`, `localhost`), carries the
host the browser reached the BFF by — the request's `Host` header without its
port. Any other host is used as written. The rule is the shared crate's
`origin::link_for`, which rp's own roster page links its drivers by too. On a
doctor-issued certificate the substituted
hostname is a SAN; an IP address is one only when doctor was given
`--extra-san`.

**The BFF's own page.** The BFF's configuration — the listening server, where
rp is, and where `pier-cam`'s page is — is edited on its own `/setup`, the shared
[`rusty-photon-setup`](../crates/rusty-photon-setup.md) crate's server page
over the BFF's `Config` (`setup.rs`), so the rule "a service's configuration is
edited on that service's `/setup`" holds for the BFF too. It is a plain form
with the crate's Security section, origin check and password rules:

- **Fields.** `server.port`, `server.bind_address`, `rp.base_url`,
  `pier_cam.url` and the `survey_camera` block's `url`,
  `device_number`, `ca_cert_path` and `timeout` render as inputs,
  the `survey_camera` fields held to the configuration's rules
  ([Configuration](#configuration)), its `auth` named as edited in the
  file as `rp.auth` is; `server.tls` and `rp.auth` are optional
  blocks the page names as edited in the configuration file, the latter's
  password never reaching the page; `server.auth` is edited in the Security
  section. A `--port` flag pins `server.port`: the page shows it pinned and
  never saves it. `pier_cam.url` shows empty while the file names no
  address; a save that names one starts the `pier_cam` block, over a block
  the file holds as `null` too, and one that empties it removes the block.
- **Validation.** On top of the config's own parse, `rp.base_url` must be an
  `http` or `https` URL carrying no credentials (`user:pass@…` — they would
  reach error messages and logs; the credential belongs in `rp.auth`), the rule
  the BFF's start holds it to. `pier_cam.url` is held to the same two rules as
  the configuration is read ([Configuration](#configuration)), before the
  form knows which field a refusal is for, so the page names the refusal
  above the form, in a message that names `pier_cam.url`; the
  `survey_camera` keys are refused the same way, each message naming its
  key.
- **rp's credential is bound to rp's address and CA.** The BFF presents
  the credential to whatever server the file names, at the address it names
  and verified by the CA it names, and a page anyone who reaches the BFF can
  save must not send rp's password to a server typed on it. A save that
  changes `rp.base_url` or `rp.ca_cert_path` therefore asks first (`409`).
  Behind the BFF's own `server.auth`, typing rp's password there keeps
  `rp.auth` for the new address; each check costs an Argon2id hash, as a
  guess against rp's own login does. A BFF without `server.auth` offers no
  password box, so a guess there needs a login set first, which the
  operator would meet on their next visit. Left blank, or without the box, the save
  removes `rp.auth` from the file and the saved page says so, naming the
  field that changed. A removed credential is set again in
  the file, or by `doctor --fix` when the new address names this machine
  ([doctor.md](doctor.md) § Client-target joins). The page does this with
  the crate's `with_bound_credential`
  ([rusty-photon-setup.md](../crates/rusty-photon-setup.md) § Credentials).
  The credential the BFF presents to the survey camera,
  `survey_camera.auth`, is bound to `survey_camera.url` and
  `survey_camera.ca_cert_path` the same way, its password off the page
  too.
- **Saving.** The BFF has no in-process reload, so a save is persisted
  atomically and takes effect at the next start (`SaveDisposition::Restart`):
  the saved page names the fields that wait for it and says how to restart
  (`systemctl restart rusty-photon-ui-htmx`, the SCM, `brew services`).
  Sentinel's dashboard has a restart button per service for an operator who
  prefers a click.

## Targets inbox (`/targets`)

The operator surface for rp's [Target Store](rp.md#target-store).
Imports land *paused* (`active: false`) with default goals and no framing
angle; this page is where the operator reviews them: attach or adjust
acquisition goals, set the position angle, then **activate** the target
into the planner's rotation — or **discard** it. Operator-created targets
appear too (the store is one list); the inbox is simply the pending
subset.

### Transport: the BFF's first MCP client

Target CRUD is **MCP-only** on rp by design (rp.md Tenet 8 and
§ Target Store: a browser-facing target UI "would need to be an MCP
client like the orchestrator, not a REST caller"). The page drives rp's
target tools — `list_targets`, `get_target`, `update_target`,
`set_goals`, `delete_target` — and reads `get_target_context` and
`get_train_info` beside them, through the standard
[`rp-mcp-client`](../decisions/017-standard-mcp-client-construction.md)
crate, constructed from the
**same required [`rp` block](#configuration)** the REST surfaces use:
the MCP URL is `rp.base_url` + `/mcp`, the credential is `rp.auth`, and
the CA is `rp.ca_cert_path`. No new config keys — one rp target, two
transports, and doctor's existing client-target join over that block
covers both.

**Clients are per-request.** Each page request connects, makes its
burst of tool calls, and drops the client — the BFF never holds a
standing MCP client. An idle rmcp client holds an open POST that
stalls rp's graceful stop, and the transport is session-less, so
dropping the client loses nothing — planetarium-bridge holds no
standing client for the same reason. It is also the same philosophy as
the REST reads'
`Connection: close` — target review is low-frequency; connection reuse
buys nothing.

The three-way `rp-mcp-client` error split maps onto page states:
connect/`Request` failures render the *unavailable* card (below), `Tool`
errors surface as form/field errors (rp is healthy and rejected the
input), and `Malformed` renders a generic error banner.

### The inbox page (`GET /targets`)

Three data fetches back the page, all MCP calls on the one configured
rp: `list_targets` (no `active_only` filter — the page shows both
populations), `get_target_context` for three joins rp's target rows
don't carry (rp.md § Target MCP tools), and `get_night` for each
target's night:

- **The filter roster** — each name in every
  `equipment.filter_wheels[].filters`, the same list rp validates goals
  against at write time (rp.md § Target Store).
- **The readout modes** — each mode the imaging trains' cameras list,
  the same list rp validates a goal's `readout_mode` against at write
  time. rp records each camera's list in its configuration as the
  camera connects, so the list is there while the cameras are powered
  down (rp.md § Camera Readout Modes).
- **Train position-angle defaults** — each imaging train's
  `default_position_angle_degrees` (rp.md § Position angle), for the PA
  field's inherit hint.
- **Tonight** — `get_night` with no `night` and no `time`: the night in
  progress, or by day the coming one, its sunset, darkness and sunrise,
  and each target's windows above its altitude floor in the dark, its
  transit, its least separation from the Moon and the spans when the
  Moon holds back its goals, by the planner's own rules (rp.md § The
  Night).

All are rp's to state: the BFF reads them as rp runs them, and keeps no
copy of rp's configuration, of the planner's rules or of the site.

Behavioral contract:

- **Happy path:** a head and two sections, in a column as wide as
  the screen up to 1140 pixels (the other pages keep to 720), since a
  row lays four columns side by side.
  - **The head:** "Targets", then how many targets are active and how
    many await review, and the integration the active targets have
    taken against the integration they plan, each summed as the review
    page's header sums one target's ([The review
    page](#the-review-page-get-targetsslug)), and the zone the list's
    times are in: "8 active · 2 to review · 44h 25m of 128h 0m taken ·
    times in CST".
  - **The controls**, between the head and the list, and outside what
    the list's answers swap, so no answer takes the search field from
    under the operator: the chips **All**, **To review** (the pending
    targets), **Up tonight** (a target with a window tonight and goals
    left, pending or active, and an active target without goals, which
    `deep_sky` images with its fallback exposure, with a window),
    **Mosaics** and **Complete** (a target with goals, every goal with
    its frames); a search, which keeps the targets whose display name,
    slug or catalog reference holds its text, case aside; and the sort,
    **Tonight** or **Name**. A chip or the sort asks for the list again
    at once, and the search a moment after its last keystroke
    (`/targets?show=…&sort=…&q=…`, a default left out), and swaps it in.
    The controls are a plain form too (`GET /targets`), so a page
    loaded with a query draws them as it chose.
  - **To review** — rows with `active == false`; **Active** —
    `active == true`. Each section's heading counts the rows the chip and
    the search keep; **To review** leaves the active section out, and a
    section the search empties says that nothing matches. The head
    counts and sums every target, whatever the chip.
  - **The order**, in each section: by default **tonight's**, by when
    the window that counts opens, the window open at the draw (through
    its last 5-minute step, as its bar draws it) or the next to open,
    then the targets whose windows tonight have all
    closed, then those with no window tonight, then complete ones,
    targets that tie in name order; the target imaging now stays where
    the order puts it, its pill marking it. **Name** orders every target
    by display name. Without the night (below), **Tonight** orders by
    name.
  - **A row**, left to right:
    - **The frame:** a thumbnail of the imaging train's frame, or a
      mosaic's panels, by [the sky](#the-sky)'s rules for the train, its
      field and its angle — the first imaging train, or a mosaic's
      `train_id`; the frame dashed where the angle its camera sits at is
      not configured. The thumbnail shows the frame or the panels whole
      and centred, with a margin, at 3 : 2, and a mosaic's grid over its
      corner ("2 × 2"). The page draws it on a plain dark field, and
      where a `survey_camera` is configured, the thumbnail asks for
      itself again once its row comes into view (`hx-get
      /targets/{slug}/thumbnail`, `hx-trigger="intersect once"`,
      `hx-swap="outerHTML"`), so rows never seen take no frame. The
      thumbnails ask one at a time, queued in the page (`hx-sync="closest
      #targets-page:queue all"`): the camera takes its frames one after
      another, a new import's first in up to two minutes, and the BFF
      speaks HTTP/1.1, of which a browser opens six connections to a
      host, so thumbnails waiting their turn at the camera would
      otherwise hold every connection, and **Activate**, **Pause** and a
      link to a review page would wait behind them. The
      answer draws the same frame over the part of the [survey
      image](#the-survey-image) the view shows, rendered as a PNG of at
      most 264 pixels across, twice the thumbnail's width, linearly
      stretched over that part alone, the plain field past the image's
      edges. When the image cannot be had, or `rp`'s facts cannot be
      read, the answer swaps nothing (`HX-Reswap: none`), and the row
      keeps the plain field; the review page's sky says why. A train
      whose field `rp` does not know, or a rig with no imaging train,
      leaves the field empty but for a mark at the target's centre, and
      asks for no image.
    - **The target:** its display name, which links to the review page
      (`/targets/{slug}`), as the thumbnail does, and a status where one
      applies: **New** for a pending target none of whose goals has a
      frame on disk, rejected ones included (each goal's `total`),
      **Paused** for a pending one with some, and **Complete** for an
      active one with goals whose every goal has its frames. Under
      them, the catalog line when present (`catalog_ref`, object type,
      magnitude), and a line of the slug, RA, Dec and the position
      angle, the explicit value or "inherit" ("m-31 · RA 0.7123 h ·
      Dec +41.269° · PA inherit"). Beside the status, every row carries
      an **Imaging now** pill, hidden but on the target `rp` is imaging
      ([Imaging now](#imaging-now-targetsimaging)). A pending row adds its provenance:
      "added by `created_by`", then the target's `notes`, which for an
      import is rp's human-readable "Imported via … from … at …" line,
      at most two lines of them, the whole in the line's title; the
      review page carries the whole provenance line. Then the row's
      buttons: **Activate** and **Discard** on a pending row, **Pause**
      on an active one, as `hx-post` buttons, **Discard**
      `hx-confirm`-guarded.
    - **Frames by filter:** a line per goal, in goal order: a swatch of
      the filter's colour, a bar of the frames taken against the goal's
      count, and the goal in the words its chip reads, with the frames
      taken before the count: "Ha 31/50 × 5m", then the binning when it
      is not `1x1` and the goal's camera settings abbreviated as its
      chip abbreviates them ("HGM g30 o30"), with the whole summary as
      the line's title ("50 × 5m Ha 1x1 · High Gain Mode 16BIT · gain
      30 · offset 30"). The frames taken and the count are the chip's
      ([The goals editor](#the-goals-editor)): `rp`'s `good` for the
      goal; for a mosaic, the goal's count times its panels against
      `good` summed over the panels, each panel's capped at the count.
      A time goal's bar and words are in integration, as its chip reads
      them, "6h 51m · 2h 10m" (asked, then good), its title "6h 51m L 1x1
      · fallback sub 2m".
      A goal that is met shows its words green, and the goal's
      stale-goal badges (below) follow its line. A goal the Moon holds
      back during the target's windows tonight says so on a line of its
      own after its line, for its longest held span: "☾ held" for the
      whole of the windows, "☾ held to 01:40" from a window's opening,
      "☾ held from 23:10" to a window's close, and "☾ held 23:10–01:40"
      between. A target without goals says "No acquisition goals yet".
    - **Integration:** the integration taken against the integration
      planned, as the review page's header reads them ("2h 35m of
      6h 40m", each goal's frames counted up to its count), beside a
      ring of the share taken, in whole percent rounded down, so the
      ring reads 100 %, and turns green, only once every goal has its
      frames; a share under 1 % reads "<1%", with the ring left empty.
      A target that has taken nothing reads "10h 0m planned", and a
      target without goals shows nothing here.
    - **Tonight**, under the integration: a bar of the night from sunset
      to sunrise, its twilight lighter, with each of the target's windows
      filled, hatched where the Moon holds back every goal the target has
      left, each span drawn through its last 5-minute step (`get_night`
      names a span's last step as its end), a tick at its transit when it
      falls within the bar, and a mark at the time of the draw; under it, the windows' times ("19:10–03:20", two windows
      "19:10–21:05, 01:40–05:15") and the Moon's least separation from the
      target while it is up during the windows ("☾ 29°"), or "☾ down"
      when it is down throughout. A target with no window tonight reads
      "Not up tonight".
  - **Times:** each time the list shows is a `<time>` element whose
    `datetime` is the time in UTC and whose text is the UTC time of day,
    and the head names the zone ("times in UTC");
    `nav.js` writes the browser's time of day and zone over them
    ([Navigation](#navigation-and-the-browsers-history)), so the operator
    reads the night in their own zone, and a browser without the script
    reads it in UTC, saying so.
  - **Without the night:** when `get_night` fails (a rig without a site,
    which the planner refuses, or rp gone between the reads), the list
    draws without it: the head says why, each row's
    cell and Moon marks are empty, **Up tonight** keeps nothing, and the
    order is by name. The other reads failing draw the unavailable card
    (below).
  - **Keeping current:** the list asks for itself again every 10 minutes
    while the page is open, so the night's mark, the window that counts
    and the order move on. What asks sits beside the list, outside what
    its answers swap, so an answer that draws the unavailable card keeps
    it, and the list comes back once rp does. A confirm dialog blocks the
    page's script, so the redraw waits for it. Every answer that draws the list
    (a chip, the search, the sort, **Activate**, **Pause**, **Discard**
    and the redraw) draws it as chosen, each carrying the controls'
    values, and they share one `hx-sync` on the controls (`replace`), so
    the newest asked is the one drawn: an answer to an older keystroke
    never lands after a newer one. The list's root names its address
    (`data-nav-address`, `/targets` and the query of what it draws),
    which `nav.js` puts in place of the entry's after each swap, so a
    choice adds no entry to the history, and Back to the list and a
    reload keep it.
  - **Filter colours:** L white, R red, G green, B blue, Ha crimson,
    OIII cyan and SII amber, matched on the filter's name without case,
    spaces or punctuation and with a bandwidth suffix dropped ("Ha 3nm"
    is Ha): `L`, `Lum`, `Luminance`; `R`, `Red`; `G`, `Green`; `B`,
    `Blue`; `Ha`, `H`, `Halpha`; `OIII`, `O3`, `O`; `SII`, `S2`, `S`.
    Any other filter is grey. The night-vision filter turns them all to
    shades of red, where the counts beside the bars still say what the
    colours do.
  - **The goals' room:** the rows share one set of columns, so every
    row's goals line up with the others' and with the head's label.
    The frames by filter take at least the width the longest row's
    lines need, the swatch, the filter, the bar at 60 pixels or more,
    the words and the camera settings, and the target's column gives
    way to them, its words wrapping, so no line reaches into the
    integration at any width the rows lay their columns side by side.
    Under 560 pixels, as an iPad held upright beside another app, a
    goal line's camera settings take a line of their own under its
    words, so the line keeps within its row.
  - **A narrow screen:** under 1000 pixels, as an iPad held upright or
    a split screen, a row keeps the thumbnail and the target beside the
    integration and the night's bar, and lays the frames by filter under
    them, across the row.

  Discard is deliberately not offered on active rows — retiring a
  target that may own captured frames should be a Pause
  (`active: false`), per rp.md's `delete_target` guidance; deleting an
  active target is still reachable from its review page, caveat shown.
- **Stale-goal flag:** a goal whose `filter` is not in the roster union
  renders a warning badge ("not in the rig's filter roster") on its
  row, after the goal's line, and in the editor, and a goal whose
  `readout_mode` is not in the readout modes renders one too ("not a
  readout mode of the rig's cameras"), as does a goal whose `binning`
  is larger on either axis than the largest of `get_target_context`'s
  `binnings`, which rp refuses ("not a binning of the rig's cameras";
  rp.md § Recorded Camera Geometry). rp names the square binnings a
  camera takes on both axes, so on a camera whose largest binning
  differs between its axes, a binning only the wider axis takes is
  badged too. An empty list flags nothing —
  rp's own permissive rule. The badge is a display-only early
  warning: rp validates a goal at write time, so a stale goal means the
  list *changed after the goal was written* (a filter wheel removed or
  its filters edited; a camera swapped, or its driver renaming its
  modes), or that an import stamped a configured default goal the rig
  does not have, which rp stores as it stands (rp.md § Import form); left
  alone it would fail mid-session at capture time. Saving a goal set
  that still carries the stale name fails with rp's own validation
  error — the BFF never re-implements the check, it only surfaces it
  early.
- **Empty states:** no targets at all → an empty-state card pointing at
  the import path (press Align in the planetarium — or `add_target`
  over MCP); an empty pending section with active rows → a short
  "inbox empty" note in that section.
- **rp unavailable:** either fetch failing (`list_targets` or
  `get_target_context` — one rp, one health state) renders an honest card
  carrying the failure detail, with **Retry**, which loads the page it is
  on again (`data-reload`): the inbox, or a review page whose read or
  button rp did not answer. The target tools are
  ungated (rp.md § Safety → In-Flight Tool Calls: reads and
  target-store writes answer while conditions are unsafe), so the card
  normally means rp is down or unreachable; rp's structured safety
  refusal (`SafetyUnsafe`) only reaches it when an operator's
  `safety.gate` gated the target tools. The card names both causes and
  the detail says which. No stale data is rendered beneath it.

#### Imaging now (`/targets/imaging`)

The page holds one SSE connection (`hx-ext="sse"
sse-connect="/targets/imaging"`), beside the list rather than in it, with
an element that takes its frames (`sse-swap="imaging"`), so a redraw, a
chip or a search keeps the pill. Every row carries the pill hidden; each
frame is a `<style>` that shows it on one target's row, or an empty one:

- **A light frame's start** (`exposure_started` whose `frame_type` is
  `Light` and whose `target` names a target) shows that target's pill,
  and a mosaic's panel (`<slug>--p<n>`, rp.md § Mosaics) its mosaic's.
  A flat, dark or bias frame, and a frame of no target, change nothing,
  so the pill stays through downloads, dithers, focus runs and
  calibration between light frames.
- **The pill goes** 10 minutes after the light frame's end (its start,
  the envelope's `timestamp`, plus its `duration`) with no light frame
  since, as soon as that frame fails (`exposure_failed` under its
  `operation_id`), or when a light frame of another target starts, which
  moves it. A flip or a centring that runs past those 10 minutes drops
  the pill until the next light frame.
- **The deadline is the connection's.** The endpoint keeps, for its own
  connection, the light frame the pill shows, and sends the empty frame
  at its deadline. A CSS animation in the frame cannot keep it: each
  redraw draws every row's pill anew, which starts its animation again.
  Each connection subscribes to rp's events from the start of the
  history rp keeps (rp.md § Events), whatever cursor the browser sends,
  and sends no `id`. Once rp's replay ends (its cursor frame) it sends the
  frame the history leaves, the empty one when no light frame in it still
  shows the pill, so a connection opened afresh or after a drop rebuilds
  the pill from rp's history, a pill a dropped connection left on the
  page goes, and a light frame that ended more than 10 minutes before the
  connection opened shows none. rp keeps its last 512
  events, so a light frame further back than those shows none after a
  reconnect.
- **rp unreachable**: the stream ends and the browser's `EventSource`
  connects again; the pill stays as drawn until it does.
- A `target` that is not a slug (lowercase letters, digits and hyphens)
  shows no pill, so an event's text never reaches the page's CSS.

### The review page (`GET /targets/{slug}`)

An unknown slug renders a "no such target" card. Otherwise the page
holds, top to bottom:

- **The header:** the display name, slug, coordinates and catalog
  line, and the integration taken against the integration planned,
  summed over the goals (each goal's `good`, up to its `desired_count`,
  and its `desired_count`, times its exposure, and a time goal's
  `good_integration`, up to its `integration`, and its `integration`:
  "4h 22m of 8h 53m taken", so frames past one goal's count make up for none another lacks and
  the taken never passes the planned; minutes alone under an hour,
  seconds alone under a minute, and no line for a target without
  goals). A mosaic plans each goal on every panel, so
  its planned integration is the goals' times its panels, against the
  `good` `rp` sums over them.
- **The sky** ([below](#the-sky)): the survey image with the imaging
  train's frame on it, or a mosaic's panels, numbered, loaded after the
  page behind a placeholder with a loading animation, and under it
  **Frame…**, a link to the [framing view](#the-framing-view).
- **The goals**, each a chip, and under them, while the goals on the
  page differ from those `rp` holds, **Unsaved changes** with a **Save**
  ([The goals editor](#the-goals-editor)).
- **Name, angle and notes**, folded in a disclosure whose summary names
  the angle the frame is at ("Name, angle and notes · the frame is at
  351.5°"; on a train with no rotator and no
  `default_position_angle_degrees`, that the angle its camera sits at is
  not configured; on a rig with no imaging train, the target's own angle
  or "inherit"), open while a field in it carries an error so the error
  shows: `display_name` (must not be empty — it
  seeds slug allocation on other paths and stays the operator's
  label), `position_angle_degrees` ([below](#the-position-angle-field))
  and `notes` (textarea; an emptied field persists as an empty note —
  the PA field is deliberately the *only* one with explicit-null
  semantics).
- **Save**, **Activate** or **Pause**, and **Delete**.

Requested as `?framing=new`, the address the framing view's **Save as
a new target** opens the new target's page at, the page says "Framing
saved as a new target." above the header, and with `&paused=m-31`,
"m-31 is paused." after it. The framing view's **Apply** goes back to
the page with no banner: the sky shows the new framing.

The page keeps the inbox's width: framing is done about once per
target, so the sky on the page is a thumbnail, and the framing view
takes the whole screen.

**Coordinates are not a text field.** They change only in the framing
view, where the move is drawn on the sky before it is saved. For a
framed import they are the centre the operator composed in the
planetarium, and a mistyped digit in a text field would move the target
where nobody sees it. The catalog fields, the slug, writer identity and
timestamps are display-only.

**Editing claims the target.** Any save, the framing view's included,
stamps `updated_by: "operator"`, so a pending import edited here stops
being upsert-eligible for repeated Aligns of the same spot — a later
nearby import creates a new pending row instead of overwriting the
operator's work. That is rp's upsert rule
([rp.md § Import form](rp.md#import-form-source)) protecting the
operator's edits, by design.

#### The sky

The sky is an SVG the BFF renders: the survey image ([The survey
image](#the-survey-image)) as its background, in the image's own
pixels, with the frame drawn over it as a polygon, a compass (north
up, east left) and a 1° scale bar. The page loads it as a fragment
(`hx-get /targets/{slug}/sky`, `hx-trigger="load"`,
`hx-swap="outerHTML"` of the placeholder), so the page renders at once
and the image follows, the BFF having taken it. Meanwhile the
placeholder holds the image's place with its [loading
animation](#waiting-for-the-survey-image) and says "Drawing the sky… A
target's first survey frame takes up to two minutes." It also keeps
the room of a caption of two lines under the image, as the sky does
however little of it its words take: a mosaic's caption is that long in a
window 500 pixels wide or wider. So **Frame…**, the goals and the buttons
below stay where they are as the sky lands, and a press aimed at one of
them meets it. What does not fit that room moves them: a note under the
caption (the camera's angle is not configured, or why there is no survey
image, with its **Retry**), a caption of more lines in a narrower window, a survey image
that is not 3 : 2, and a sky that cannot be drawn, which is its note alone.

The sky's caption names the survey and the service it came from, the
image's extent, and the frame's train, field and angle ("Survey image,
CDS/P/DSS2/color from CDS hips2fits, 16.00° × 10.67° · main 3.89° × 2.59°
at 351.5°, no rotator"), and a mosaic's grid and overlap after them ("· 2 ×
2 mosaic, 15 % overlap"). The scale bar is a degree along the image's x
axis; on an image too narrow for a degree to take half its width, it is the
longest of 30′, 10′, 5′ and 1′ that does.

**The train.** The frame is the imaging train's: the first train
`get_target_context` lists whose purpose is imaging, or, for a mosaic,
the mosaic's `train_id`. Its size is the train's
`field_of_view_degrees`, its width along the sensor's x axis. A mosaic
whose train is not among the imaging trains `get_target_context` lists
(the configuration no longer names it, or it is not an imaging train)
has no panels, as `rp` reports none: the image is drawn without them,
the note saying "the mosaic's train `main` is not an imaging train of
the rig".

**The angle** is the angle the train frames the target at (rp.md
§ Position angle): on a train with no rotator (`rotator_id` null) the
train's `default_position_angle_degrees`, the angle its camera is
mounted at, whatever the target's own angle says, since nothing turns
the camera; on a train with a rotator, the target's effective angle. A
train with no rotator and no `default_position_angle_degrees` has a
camera at an angle nobody has told rp: its frame is drawn north-up and
dashed, captioned "the angle `main`'s camera sits at is not configured
(`default_position_angle_degrees`)", and the position-angle hint says
the same, since the frame the camera takes may be turned any amount
from the one drawn. The angle is the position angle of the sensor's y axis
east of north, so on the image, north up and east left, a frame at
351.5° has its long side running from lower right to upper left. A
frame turned 180° is the same rectangle.

**The frame on the image.** The BFF places the frame's corners on the
tangent plane at the target's centre, turned to the angle, takes each
back to the sky, and projects it onto the image through the image's own
gnomonic projection, whose tangent point is the image's centre, at the
image's plate scale on each axis. The field is a length on the tangent
plane, as `rp` derives it (`pixel_size × sensor_size / focal_length`).
A mosaic draws each panel's frame, numbered at its centre, as
`rp-targets`' `Mosaic::panels` places it — the frame the camera takes at
that panel's centre (rp.md § Mosaics) — from the target's centre and the
train's field and angle `get_target_context` reports. These are the
geometry and the facts `rp` derives the `panels` it reports from, so the
panels drawn are the panels `rp` images; `rp`'s `panels` carry each
panel's centre and not its frame, so the BFF places them itself rather
than reading them. Each panel's polygon carries its number and its
centre in `rp`'s units (`data-panel`, `data-ra-hours`,
`data-dec-degrees`).

**When the frame cannot be drawn.** A train whose field rp does not
know (`field_of_view_degrees` null, rp.md § Recorded Camera Geometry)
draws the image without a frame, captioned with what is missing, from
`get_train_info`: "`main` has no `focal_length_mm`" when the train
configures none, else "the field of `main` is not known until its
camera connects", since the configuration holds no geometry for the
camera and the camera has not connected since `rp` started. A rig with
no imaging train draws the image alone.

**The plain field.** When there is no survey image, the frame is drawn
on a plain dark field of 1200 × 800 pixels, a gnomonic image centred on
the target like the survey image, three frame diagonals wide (14.0°
for rig2's `main`), so the frame keeps its true size against the
compass and the scale bar and fits at any angle; with no frame to size
it by, the field is 48″ a pixel (16.0° × 10.7°).

#### The survey image

The survey image is a frame from a
[`sky-survey-camera`](sky-survey-camera.md) instance, the repo's
Alpaca camera that renders a sky survey at any pointing, in black and
white or in colour as its [backend and
survey](sky-survey-camera.md#survey-backends) are configured, for
the optics it is configured with. The BFF is configured with one
([Configuration](#configuration) `survey_camera`) whose optics are
wider than the imaging train's, so the survey client, its cache and the
cutout geometry stay in that service and the BFF keeps none of its
own. For rig2's `main` (3.89° × 2.59°, a 4.67° diagonal), an instance
of 1200 × 800 pixels of 10 µm at 43 mm gives 48″ a pixel and 16.0° ×
10.7°: room for the frame at any angle, and for a 3 × 3 mosaic at 10 %
overlap (about 11.0° × 7.3°).

**Taking it.** The BFF uses the camera for one frame at a time, since
the camera has one pointing and one exposure in flight: a second sky
waits for the first frame. For a frame it:

1. reads the server's device list, takes the camera at
   `survey_camera.device_number` among its cameras, and connects it
   when it is not connected (a simulator, so nothing physical moves);
2. points it at the target's centre (the mosaic's, for a mosaic),
   `POST /sky-survey/position {ra, dec, rotation: 0}`, and asks for the
   optics' own field, `POST /sky-survey/field {"fov_x_deg": null}`, or
   for the framing view's [wider survey image](#the-wider-survey-image)
   four times the survey image's ([sky-survey-camera.md § Derived
   Quantities](sky-survey-camera.md#derived-quantities), *The field*);
3. takes a 1 s light exposure (the simulator ignores the duration) and
   waits for `ImageReady`, within `survey_camera.timeout`;
4. reads the frame as ImageBytes through the `ascom-alpaca` client, as
   rp reads its cameras' frames, and the camera's plate scale from
   `GET /sky-survey/optics` ([sky-survey-camera.md § Custom HTTP
   Endpoints](sky-survey-camera.md#custom-http-endpoints-runtime-pointing-api)),
   whose size the frame must have. The frame is one plane, or three
   (red, green, blue) from a colour survey;
5. reads the survey's name and the credit of the service that serves it
   from `GET /sky-survey/survey`, for the caption, and the backend
   that serves it, by which the framing view decides whether to take a
   [wider survey image](#the-wider-survey-image). A frame whose survey
   cannot be read is drawn all the same, its caption without them.

A frame the BFF gives up on at the limit is left to finish, not
aborted, and the next frame waits for it, within its own limit, before
it points the camera, since the camera takes no second exposure while
one is in flight. The cutout it fetches lands in the instance's cache,
where the next frame of the pointing finds it.

At rotation 0 the frame is the gnomonic image the survey renders, centred
on the pointing, at the instance's plate scale, top row first as any
camera's frame is ([sky-survey-camera.md § Derived
Quantities](sky-survey-camera.md#derived-quantities)): the BFF draws
row 0 at the top, north up and east left, and projects the train's
frame onto it on that basis.

**Rendering it.** The BFF turns the frame into an 8-bit PNG with
[`rusty-photon-preview`](../crates/rusty-photon-preview.md): one plane
into a grayscale one, under the linear percentile stretch `polar-align`'s
preview renders its frames with (the framing view keeps its levels in
its form, for the [wider survey image](#the-wider-survey-image)), and
three into a colour one, under that crate's gamma curve. The PNG is at most 800 pixels wide for the review
page's thumbnail (2400 for the [framing view](#the-framing-view), which
fills the screen), and the BFF embeds it in the drawing as the SVG `<image>`'s data URI, stretched
over the image's own pixels. There is no image route. The caption
names the survey the instance renders and credits the service, as CDS
asks of hips2fits' users.

**Keeping frames.** The BFF keeps the last 32 frames the camera took, in
memory, by the pointing and the field each was taken at (about 4 MB each for rig2's
1200 × 800 instance; 12 MB, so some 370 MB in all, where the survey is
in colour), so the targets list's thumbnails, the review page's sky and
the framing view draw a pointing's frame once taken without a second
exposure, and a list drawn again, after **Activate**
or **Pause**, answers its thumbnails at once. A frame is kept as the
camera handed it back, with the plate scale it was taken at and the
survey it shows, and used again only for the same pointing and field,
and while the instance still renders that survey: each use asks the
instance (`GET /sky-survey/survey`, which takes no frame), a frame of
another survey goes and the pointing is taken anew, and a frame stands
while the instance cannot say. The one used longest ago goes when a
33rd comes. Two asks for a pointing the BFF does not hold take one
frame: the second waits for the first, as the camera takes one frame
at a time, and is answered with the frame the first took. A frame that
fails is not kept, so the next ask, **Retry** among them, asks the
camera again. A restart of the BFF starts with none kept, and its
first frame of each pointing is a cutout `sky-survey-camera` keeps in
its own cache (`survey.cache_dir`), a matter of seconds. A frame kept
from before the instance's optics changed is still drawn true, by the
plate scale it carries, until it goes.

**When the image cannot be had.** With no `survey_camera` configured,
or when the camera is unreachable, refuses the pointing or the
exposure, fails it (the survey unreachable from the rig) or is not ready
within the timeout, the frame is drawn on a plain dark field with the
compass and scale bar, captioned with the reason, and a **Retry**
where one can help. The frame is drawn either way. **Retry** re-fetches
the fragment (`hx-get /targets/{slug}/sky`, `hx-target="#sky"`); it is
offered for every reason but three a new attempt cannot mend: no
`survey_camera` configured, a server that lists no camera at the device
number, and a frame the sky cannot be drawn on (not the optics' size,
or of neither one plane nor three). When rp's facts for the sky cannot be read, the section
says so with **Retry**, and draws nothing.

#### Waiting for the survey image

A target's first survey frame is a survey cutout the instance has not
cached, which takes up to two minutes, longer than a browser is sure to
wait for a page. So no page waits for one: the review page loads its
sky, and the framing view's page its view, as a fragment once the page
has rendered (`hx-trigger="load"`, `hx-swap="outerHTML"` of a
placeholder), and htmx sets no time limit on the request
(`htmx.config.timeout` is 0). The placeholder says what it waits for —
"Drawing the sky…" on the review page, "Taking the survey image…" in the
framing view, each followed by "A target's first survey frame takes up
to two minutes." — beside its loading animation, a ring that turns
(`span.spinner`, hidden from screen readers, which read the words). A
**Retry** asking again turns a smaller ring beside it while its request
is in flight, by the `htmx-request` class htmx gives the element that
asked.

A placeholder whose request the connection loses (a dropped network, the
BFF restarting) says so: every answer the BFF sends replaces the
placeholder, so one still on the page once htmx has taken its
`htmx-request` class away has lost its request. The stylesheet then
shows, in place of the loading animation, "The connection ended before
the sky arrived." (or "… the view arrived.") with **Retry**, a second
late, so the instant before htmx sends the request shows no failure.
This is CSS on the placeholder's own markup, no script. The view
answers with the page's title too, the target's display name, which
htmx takes for the page's, so a page that answered with the slug, rp
being unreadable then, is named after a **Retry** brings the view.

The ring is CSS alone: a `transform` keyframe and border colours, which
every engine animates, WebKit's included, and which the night-vision
filter turns red with the rest of the page. Where the reader asks for
reduced motion (`prefers-reduced-motion: reduce`) the ring stands still,
three quarters drawn, so the placeholder still shows that it waits. The
review page's placeholder holds the place of the image, at its 3 : 2,
where the engine knows `aspect-ratio`, and at least 120 pixels tall
where it does not.

#### The position-angle field

The field must keep "inherit the train default" and "explicit 0°
north-up" distinguishable (rp.md § Position angle):

- **Rendered:** the target's explicit angle when set; **blank** when
  inheriting. The hint line names what blank currently means, from the
  config join: the imaging trains' configured defaults ("blank =
  inherit — main: 351.5°") or "blank = inherit — north-up (0°)" when no
  train carries a default. On a train with no rotator it adds that the
  train's frames are at its angle whatever the field says ("main has no
  rotator: its frames are at 351.5°"), or, with no default, that the
  angle the camera sits at is not configured ("main has no rotator, and
  the angle its camera sits at is not configured
  (default_position_angle_degrees)"), one line for each imaging train
  with no rotator.
- **Submitted:** blank → `update_target` is sent an **explicit `null`**
  (clear back to inherit — idempotent when already inheriting); a
  parseable number → sent as that number, so `"0"` is an explicit
  `0.0`, never collapsed with blank, and `"-0"` is sent as `0.0`
  rather than a negative zero; a non-numeric value → a BFF-side
  field error re-rendering the form with the input preserved. Domain
  errors (out of `[0, 360)`, non-finite) come back from rp's validator
  naming the field and re-render the same way — the BFF parses
  numeric-ness only and never re-implements the domain rule.

#### The goals editor

Each goal rests as a **chip**: its filter, what it asks for, its binning when it is not `1x1` (so two goals that
differ only in binning read apart), the camera setting it names,
abbreviated (`HGM g56`: the mode's initials, a word that starts with no
letter adding none, and `g` and `o` for gain and offset), and its
progress. A goal takes one of two forms (rp.md § Goal forms), and its
chip reads in the form's own terms:

- **a fixed goal** as its count and exposure, `L 100 × 1m`, with
  `good/count` beside its bar;
- **a time goal** as the integration asked and then the good integration,
  `L 6h 51m · 2h 10m`, in hours and minutes as the header reads them,
  with the bar after it. A mosaic asks it of every panel, so its good
  integration names what they are asked between them: `L 2h 0m · 5h 10m
  of 8h 0m`.

A fixed goal's bar is `rp`'s good frames for the goal
(`get_target`'s progress) against the count on the page, so a count
changed from 25 to 26 reads `26/26` at once. A mosaic's bar counts the
goal's count on every panel, and its `good` sums each panel's good
frames, as `get_target` reports its panels, capped at the count on the
page, as `rp` caps them at the count it holds (rp.md § Mosaics), so a
changed count reads at once what `rp` reads once it is saved: a 2 × 2
mosaic's `L 100 × 1m` with panels at 130, 20, 0 and 0 frames reads
`120/400`, and `140/480` once its count reads 120. While `rp` reports
no panels for a mosaic (its field unknown), the bar is `rp`'s own sum,
shown only while the count is the one `rp` holds. A time goal's bar
reads the same way in integration: the `good_integration` `rp` reports
against the integration on the page, each panel's capped at it. A
changed count or integration keeps the bar,
since the frames taken still count, and so does a changed fallback sub,
which counts no frame; a goal whose form, filter, binning,
exposure or camera settings differ from those `rp` holds shows none
until it is saved, since `rp` counts its frames afresh, and nor does a
count that is not a positive whole number or an integration that is not
a duration above zero.

Pressing a chip opens it in place as its **editor row**, and the row's
**Done** closes it back into a chip: the chip's `hx-get
/targets/goal-row` and the row's `hx-get /targets/goal-chip` each name
the goal's key (`?key=<key>`), send the goals card's fields
(`hx-include="#goals"`) and swap in the other (`hx-swap="outerHTML"`),
both rendered by the BFF from the same fields, so nothing is lost
either way. **Done** on a row whose every field is empty removes it, as
a save drops it.

**Done keeps an edit on the page; only Save writes it.** So the page
says what a save would change:

- A chip whose goal differs from the one `rp` holds under its key, in
  any field, the count included, carries **not saved**; a chip of a goal
  `rp` holds none of — one **Add goal** appended — carries **new, not
  saved**. An open row carries neither: it is being edited.
- Under the chips, **Unsaved changes** names how many goals are
  changed, new and removed (`Unsaved changes · 1 changed · 1 removed`)
  beside a **Save** of its own, a submit button of the review form, so
  it saves what the page's **Save** saves. It shows whenever the goals
  on the page differ from those `rp` holds: a goal changed, a goal added
  that names anything (a blank row is dropped on save, so it changes
  nothing), a goal removed. An edit in an open row counts as soon as it
  is made: a moment after any of the row's fields changes, the row asks
  for the banner again, so an edit typed and never closed with **Done**
  still shows.
- A successful save draws the page again from `rp`, so both are gone.

The BFF does the comparing; the page runs no script of its own for it.
The goals card carries what `rp` held when the page was read in one
hidden field, `held`, outside `#goal-rows`, so removing a goal leaves
it: the target's panels and, under each stored goal's key, the goal's
fields as `rp` holds them and its good frames, a mosaic's on each of
its panels too, as JSON. Every control of a chip or a row that asks the
BFF for a fragment — a chip's press, **Done**, **Remove**, **Other…**
and **Settings in use** — sends the whole goals card, `held` included,
and the BFF answers the goal's chip or row, drawn against `held`, and,
out of band (`hx-swap-oob="innerHTML"` into `#goals-unsaved`), the
banner for every goal the card sent, the removed goal left out. An open
row's own request for the banner (`hx-get /targets/goals-unsaved`,
`hx-trigger="input delay:300ms"`: the `input` a typed character or a
menu's choice raises bubbles to the row) sends the card too, and its
answer, the banner alone, fills `#goals-unsaved`. Every control in the
row that asks for a fragment names its own target, include and swap,
so none inherits the row's, and a row such a control swaps away before
the pause ends asks for nothing, since htmx issues no request from an
element out of the page. A goal is compared field by field, each as the
form carries it, trimmed. **Add goal** answers its blank row alone,
since a blank row changes nothing a save writes.

**Each goal's fields are named by the goal's key**, `goal[<key>][filter]`
and so on: a stored goal's index, or, for a row **Add goal** appended,
a random key the BFF gives the fragment, which never meets an index. A
key is letters and digits, so it rides a fragment's URL as it is; a
field named under any other key is no goal's. A chip and its row send
different fields — the chip its goal's fields as hidden inputs, the row
its fields and an `open` marker — so the BFF groups the submitted
fields by key, in the order the keys appear, never by zipping columns,
and draws each goal again as it was submitted. Within a goal, a `fill`
value from **Settings in use** stands for `readout_mode`, `gain` and
`offset`; without one (the menu's blank entry) the three fields are
read. The exposure field is the menu or, after **Other…**, the text
input of the same name. The form submits every goal, open or not. **Add
goal** appends an open, blank row, each menu on a blank entry; a row's
**Remove** swaps it away. A goal whose filter, binning or readout mode
is stale carries its badge on the chip and in the row (§ The inbox
page).

The editor row offers a menu wherever rp names the choices, and shows
every field of the goal, the three camera settings (rp.md § Goal camera
settings) included, a stored goal's opening on its own values and a
blank one blank:

- **Filter** — a `<select>` of the filter roster
  (`get_target_context.filters`). A stored filter outside the roster is
  one more option, chosen and badged, so the goal stays as it is until
  another is picked. With no roster, a text input.
- **Goal** — a `<select>` of the two forms, **Frames** and
  **Integration**, a blank row opening on **Frames**. It decides which of
  the fields below the row shows, and a change draws the row again in the
  other form with what it asked carried over: frames become their count
  times their exposure, with the exposure as the fallback sub, and an
  integration becomes as many frames of its fallback sub as reach it. What
  the row held in one form is sent in the other only once the menu says
  so, so a save pressed before that answer lands writes the form chosen.
  A count or a duration that does not read carries no integration or
  count over, and the field waits blank.
- **Integration** (of a time goal) — a humantime text input (`6h 51m`).
- **Fallback sub** (of a time goal) — the sub length the planner takes
  while it knows no better one: a `<select>` of the lengths
  `get_target_context.dark_exposures` names (rp.md § Dark exposures),
  shortest first, a stored one outside them one more option, chosen, and
  **Other…** as on the exposure menu. Without a ladder on any imaging
  camera, the menu offers the durations the store's goals use, as the
  exposure menu does.
- **Exposure** (of a fixed goal) — a `<select>` of the durations the store's goals use
  (from `list_targets`), shortest first, and **Other…**, which swaps the
  menu for a humantime text input (`5m`, `120s`) — an
  `hx-trigger="change[target.value=='other']"` swap of the row, drawn
  again from its fields. A stored duration is always among the options;
  a duration rp cannot read is offered last. A text input while the
  store's goals use none.
- **Frames** (of a fixed goal) — a text input, so the BFF sees what was
  typed.
- **Binning** — a `<select>` of `get_target_context.binnings`, a stored
  binning outside them one more option, chosen, and badged when rp
  would refuse it (larger on either axis than the largest binning rp
  names, § The inbox page); a text input while rp names none.
- **Readout mode** — a `<select>` of `get_target_context.readout_modes`
  after a blank "camera's mode", which leaves the camera's mode alone,
  so a name no camera lists cannot be chosen; a stored mode outside
  them is one more option, chosen and badged. A text input while rp
  names none.
- **Gain** and **Offset** — text inputs. A blank setting is left out of
  the goal, which then leaves the camera's own value alone.
- **Settings in use** — a quick fill of the three camera settings: a
  `<select>` resting on a blank "choose to fill…", then **camera's own
  settings** (all three unset), then each combination of
  `readout_mode`, `gain` and `offset` the store's goals use, by mode and
  then gain and offset, as "PhotoGraphic DSO 16BIT · gain 30 · offset
  30". A choice draws the row again (the menu's own `change`, htmx's
  default for a `<select>`) with the three fields set to it and the
  menu back on its blank entry. An option's value carries the three —
  gain, offset and then the mode, separated by `|`, so a mode name is
  whole after the second. Since the menu always rests on its blank
  entry, it stands for the three fields only for the choice just made —
  in the row drawn again, or in a save pressed before that answer lands
  — and never overrides what was typed into them. The menu stays beside
  the fields because the store's combinations are the few settings a
  rig's cameras run at, and on a tablet one choice fills three fields.

The editor carries every field of a goal, in the goal's own form,
because `set_goals` replaces the whole set: a setting the form did not
carry would be dropped from the goal on every save, and a time goal
whose fields it lost would be rewritten by a save that edited another
goal. Rows with every field empty are dropped on
submit as belt-and-braces. The BFF passes the strings through —
`binning` and duration validation is rp's (`GoalWire`'s
per-field errors), surfaced in the goals banner on the re-rendered form
with every goal preserved and the offending goal open — the goal rp's
`goals[<index>]` names — and so are an overlapping pair of goals, which
names no one goal, and a camera setting the rig's file naming pattern
cannot carry. A frame count that is not a whole number is the banner's
too, its goal open. A `gain` or `offset` that is not an integer is a
field error the BFF reports itself, as for the position angle, its goal
open with the error on the field, and nothing is written.

### Saving (`POST /targets/{slug}`)

One submit maps to two tool calls on one per-request session:
`update_target` with the scalar subset (display name, notes,
and the PA per the tri-state mapping), then `set_goals` with the full
goal list (atomic replacement per call). A `Tool` error on either
re-renders the form with the error placed on its field and every
submitted value preserved; when `update_target` succeeded and
`set_goals` failed, the banner says so honestly ("details saved; goals
were not") rather than pretending the whole save rolled back — the
store has no cross-call transaction, and hiding the partial apply would
misreport rp's actual state. Success re-renders the form from a fresh
`get_target` with a "Saved" confirmation, so the goals card's marks and
**Unsaved changes** are gone. The goals card's `held` field rides the
submission too, and the save reads nothing from it: `set_goals` is sent
the goals the page holds.

### Activate / pause / discard

- `POST /targets/{slug}/active` (`active=true|false`) →
  `update_target {active}`. Activating is how a pending target enters
  the planner's candidate set (rp.md § Target MCP tools); pausing
  retires an active one without touching its frames. Success answers
  the inbox, or, for the review page's buttons (`from=review`), the
  page's buttons drawn again from `get_target` (`#review-actions`), so
  the page stays where it is, its form as the operator left it, with
  its button flipped; a tool error renders the error card, over the
  whole review page for its buttons (`HX-Retarget: #targets-page`).
- `POST /targets/{slug}/delete` → `delete_target`. The review page's
  delete button carries rp.md's caveat as help text (frames on disk are
  left orphaned; prefer Pause for targets that have captured frames)
  and an `hx-confirm` guard. Success answers the inbox, or, for the
  review page's button (`from=review`), `nav-up` to `/targets`, so the
  page of a target that no longer exists leaves the history.
- Each answer swaps in under the address the page has, pushing none
  ([Navigation and the browser's
  history](#navigation-and-the-browsers-history)).

### The framing view

`GET /targets/{slug}/frame` — a page of its own, without the nav: the
survey image fills the window with the frame on it, under a bar that
names the target, the train with its field and angle ("main · 3.89° ×
2.59° · 351.5° · no rotator"), a mosaic's grid ("3 × 2") and
**Overlap**, the zoom's **−**, **+** and **Fit**, **Suggest exposures**
where `exposure-model` is installed ([Suggest
exposures](#suggest-exposures)), with **Cancel** and **Apply**. The **+**
and **−** on the sides of the frame make and unmake a mosaic (*The
handles*, below); nothing in the bar does.

**The page answers at once.** The view takes a survey frame, and a
target's first takes up to two minutes ([Waiting for the survey
image](#waiting-for-the-survey-image)), so the page answers from rp's
reads alone (`get_target`, and `get_target_context` for the train): the
bar names the target and, when rp's configuration reads, the train with
its field and angle; **Cancel** is there, and **Apply** is drawn but
cannot be pressed (`disabled`), since there is no view yet to apply.
Under the bar the placeholder, its loading animation turning, loads the
view once the page has rendered (`hx-get
/targets/{slug}/frame/view`, `hx-trigger="load"`, `hx-swap="outerHTML"`
of `#framing`), and the view takes the page's place below its head: the
bar with a mosaic's grid and **Overlap**, the zoom and a pressable
**Apply**, the notes, and the form round the drawing, so everything below
works on the view as it arrives. The image, its projection and the frame are
the sky's ([The sky](#the-sky)), read
the same way, a mosaic's frame its own train's; the survey image is
rendered at its own size, at most 2400 pixels wide, since the view
fills the screen with it. The saved frame, or the saved mosaic's
panels, stays on the image as a dashed outline while the operator moves
the frame over it.

The bar names the train's field and angle as the sky's caption does: a
train with a rotator drops "no rotator", a camera whose angle is not
configured reads "angle not configured" and its frame is drawn north-up
and dashed, with the sky's note under the bar; a train whose field rp
does not know reads "main · field not known", and a rig with no imaging
train "no imaging train". With no frame to draw, the view draws the
target's centre as a cross, which moves as the frame does, says why
under the bar in the sky's words, and offers no handles and no grid or
**Overlap**, so a mosaic stays as it is saved. When the image cannot be had,
the frame is drawn on the plain field with the reason under the bar and,
where asking again can help, **Retry**, which asks for the view again
(`hx-get /targets/{slug}/frame/view`, `hx-target="#framing"`,
`hx-swap="outerHTML"`) in place of the one shown. When rp's facts for
the view cannot be read (an unknown slug, rp down), the view's place
says so with **Retry** and a link back to the review page, and offers
no **Apply**: the page itself when the target cannot be read as it
answers, the view when rp fails between the two.

**The form.** The view is one form. Beside the move it carries what the
drawing is in, which the page keeps for its life: the saved centre as rp
stores it (`ra_hours`, `dec_degrees`), which is the image's tangent
point; the image's size in pixels (`width`, `height`) and plate scale on
each axis (`scale_x`, `scale_y`, arcseconds a pixel); the frame — the
train (`train`), its field (`field_width`, `field_height`, degrees) and
the angle it is at (`angle`, left out when the camera's angle is not
configured), all three left out when there is no frame; and, for a
target saved as a mosaic, its grid (`saved_grid`, as `2x2`), its overlap
(`saved_overlap`), its panels' numbers (`saved_numbers`, along each row
and then down the rows, as `1 2 3 4`) and its anchor panel
(`saved_anchor`, blank for a grid without one); and, for a black and white
survey image, the stretch its PNG was rendered at (`levels`, the low and
high values it is stretched between, as `1834 9321`), which the [wider
survey image](#the-wider-survey-image) is rendered at too. The bar
carries the framing asked for: `grid`, blank for a single frame and as
`3x2` for a mosaic, with a mosaic's `numbers` and `anchor`, all three
hidden beside the grid's text; and `overlap`. A form with a frame always
has its `grid`: one without it is refused naming the field, since read as
a single frame it would let a mosaic's panels go. So is a grid whose
`numbers` or `anchor` the form does not carry, or that do not fit it, as
one that cannot be read is: numbered afresh, its panels would take each
other's frames. The readout and **Apply** place the move through these, so a
drag costs no survey
frame and the frame the readout draws is the frame the view drew,
whatever rp's configuration says meanwhile.

**Moving the frame.** The operator drags the frame (or the mosaic's
panels, which move as one grid) with one pointer — a mouse, a finger or
a pen — anywhere on the drawing, or
nudges it with the arrow keys by 1′ (5′ with Shift), the image's scale
in the drawing's `data-arcsec-per-px`. The drag is `framing.js`
([below](#the-framing-script)): it moves the frame under the pointer
and writes the drag's offset, in image pixels (right and down), in the
form's `dx` and `dy` fields. At the end of each drag, and after each
nudge, it asks the BFF for the readout
(`hx-get /targets/{slug}/frame/readout` with the form,
`hx-sync="this:queue last"`, so one readout is in flight at a time and
the last asked for follows it). The move lives in one place, the
form's `east` and `north`, the move from the saved centre in arcminutes
on its tangent plane: the readout takes the centre they reach to the
image, moves it by `dx` and `dy`, takes that pixel back to the sky
through the image's projection, and answers the new centre's place on
the saved centre's plane as `east` and `north`, with `dx` and `dy` at
zero. It answers the new centre in RA and Dec and the move ("RA 0.7886
h · Dec +41.242° · moved 60.0′ east"; "the saved centre" before any
move), and, when the target has frames, how many rp counts against its
goals and how much of the new field keeps of the saved one ("62 frames
taken · the new field keeps 70 % of the saved one"). The share is the
area the two frames have in common over a frame's on the saved centre's
tangent plane, each the frame the camera takes at its centre, so the
frame moved in right ascension away from the equator is turned on that
plane, as the camera held at its angle to the local north takes it. A
mosaic moved with its panels at their places (its grid unchanged) says
the least share any panel keeps of its own saved field ("62 frames
taken · each panel keeps at least 70 % of its saved field"); a framing
whose panels are not the saved ones (another grid, the same one with its
panels in other cells, a single frame made a mosaic or a mosaic made
single) counts the frames alone, or, when **Apply** moves them to other
names, says that ([below](#the-framing-view), *The target's frames move
with it*).
The answer also redraws the frame, or the panels, at the new
centre, so what the operator frames on is the frame the camera will
take there, not the drawing dragged. A form the readout cannot read is
answered `400`, which htmx swaps nowhere, so the frame stays where it
was dragged; frames rp cannot count are said so, and the move answered
all the same. The BFF turns pixels into sky through the image's own
projection; the script does no astronomy.

**The drawing** is one SVG over the image, which the page defines once,
in an SVG of its own (`#framing-image`, the survey image's PNG or the
plain field), and the drawing draws by reference (`<use
href="#framing-image">`): each readout answers the drawing afresh
(`#framing-live`, `hx-swap="outerHTML"`) — the image by reference, the
saved frame or panels, the compass and the scale bar, and the frame or
panels to move — with the move's fields and the readout, so the image
is sent once whatever part of it the drawing shows. A single frame's own
part of the image is three frame diagonals wide round the saved centre,
at the image's proportions (14° on rig2's `main`, inside the 16° × 10.7°
image), or the whole image when the image is no wider than that or
there is no frame; a mosaic's is the whole of it. A framing shows its
own part, or, where the frame or the grid with its handles reaches past
it, the smallest view at the image's proportions that holds both that
part and the framing with its handles, at most the [widest
view](#the-wider-survey-image), four times the image round its centre.
The handles lie in a margin round the framing a tenth of the view's
height wide: each takes its press across a twelfth of the height shown,
its centre a radius and a quarter beyond its side's middle, so it reaches
2.25 twenty-fourths of that height beyond the side (*The handles' size
and keys*, below). So a single frame dragged toward the edge of
its own part widens the view as soon as its **+** would pass that
edge, not once the frame itself does, and no **+** lies outside the view.
That is the framing's own view, which **Fit** returns to. Under
everything the drawing draws the plain dark field the sky draws without
an image (`#050507`) over the widest view, and the [wider survey
image](#the-wider-survey-image) over it once the view has one, so past
the survey image's edges the view shows them, the compass, the scale
bar, the frames, the panels and the handles drawn and pressable there as
on the image. A single frame and a mosaic show the one image, so a press
changes only the drawing's `viewBox`, and `dx`, `dy`, `east` and
`north` keep their meaning. A mosaic wider than the images the view
holds is drawn as far as the drawing reaches, and the readout says so
([The wider survey image](#the-wider-survey-image), *The readout's
lines*).

**Zoom.** A target a few arcminutes across is a few dozen pixels of the
survey image (M 106, 18′, is 22 of the 1200 pixels of rig2's 16° image),
so the drawing zooms. Two fingers on it pinch: the view grows and
shrinks with their spread round the point of the image under their
midpoint, which stays under it, so moving both fingers pans the view
too. The bar's **−** and **+** zoom out and in by a factor of two round
the centre of the part of the image the drawing shows, and **Fit**
returns to the framing's own view; on the focused drawing `+` (or `=`)
and `-` do as **+** and **−**. A zoom is a view of the same image: it
changes only the drawing's `viewBox`, at the image's proportions, never
wider than the widest view, the part of the drawing round the image's
centre four times the image's width and height (4800 × 3200 of the
image's pixels round rig2's 1200 × 800, 64.0° × 42.6°), never beyond
it, and never narrower than an eighth of the framing's own part of the
image (132 of the image's pixels across a single frame's 1053 on rig2's
`main`, 1.75°). Zoomed out past the image, the view shows the plain
field and the wider survey image, which the view takes once it reaches
there ([below](#the-wider-survey-image)). The frame moves in the image's pixels, which the
script reads through the drawing's own screen transform, so a drag, a
nudge, the readout, **Apply** and **Save as a new target** are the same
at any zoom: a drag across a hundred screen pixels moves the frame a
quarter as far on the sky at four times the zoom. The frame's and
panels' outlines, the centre's cross and the compass's and scale bar's
lines keep their width on the screen (`vector-effect:
non-scaling-stroke`), and each readout draws the compass and the scale
bar in the corners of the part of the image shown, at their size on the
screen — the scale bar the longest of 1°, 30′, 10′, 5′ and 1′ that
takes at most half its width — a mosaic's panel numbers at a third
of a panel's height, at most a twelfth of the height shown, so a zoomed
panel's number does not cover what is framed in it, and the handles on
the frame's sides a twelfth of the height shown across, so each stays a
fingertip wide (below).

**The zoom survives the readout.** Each readout answers the drawing
afresh, so the form carries the zoom: `zoom`, the
part of the image the drawing shows as a `viewBox` in the image's
pixels (`500 300 200 133.33`), or blank for the framing's own view. It
lies in the bar, outside the drawing the readout answers, so the script
writes it, and only the readout of a press that makes a mosaic of a
single frame, or a single frame of a mosaic, answers it (below). The
readout draws the drawing
through the zoom the form carries, made a zoom of the framing drawn: as
wide as it, but no wider than the widest view nor narrower than an
eighth of the framing's own part of the image, at the image's
proportions, centred where it was, and moved back inside the widest view
where it would reach beyond it. A single frame and a mosaic zoom within
the one widest view, so a zoom stays as it is when one becomes the
other, but where it is narrower than an eighth of the new framing's own
part. The drawing carries the framing's own view as `data-fit`, the widest
view as `data-widest` and the narrowest
zoom as `data-min-width`, within which the script zooms, so the zoom the
script shows is the one the next
readout draws, and the sky's geometry stays the BFF's: the zoom is a
rectangle of the image, which the script scales and moves. A `zoom` the
readout cannot read is answered `400`, as the rest of the form is;
**Apply** and **Save as a new target** do not read it.

**The angle** is the train's ([The sky](#the-sky)). The framing view
does not turn the frame: on a train with no rotator nothing turns the
camera, and turning the frame on a train with a rotator is
[deferred](#deferred).

**A mosaic.** While the framing is a mosaic the bar names the grid,
columns × rows along the frame's width and height ("3 × 2"), which the
handles on the drawing shape (below), and offers **Overlap** 10 %, 15 %,
20 %, 25 % and 30 %. A single frame's bar shows neither: the stylesheet
hides them while the form's `grid` is blank, so a readout's answer leaves
**Overlap** as it is, and what the operator chose in it survives every
press. A target that is a mosaic opens with its own grid and overlap, the
overlap offered whatever it is (a 12 % overlap among the overlaps), so
**Apply** sends them back unchanged unless the operator changes them. For
a target that is not one **Overlap** opens on 15 %, and what it holds,
shown or not, is the overlap a **+** grows a single frame at. A change of
overlap asks for the readout, as the end of a drag does (the stage's
`hx-trigger="readout, change from:#framing-mosaic-controls"`). The
readout of a mosaic draws the
panels, numbered at their centres as rp numbers them, and a caption
naming the mosaic's extent (each axis a frame's length times the panels
along it, less the overlaps), its total planned integration (the goals'
times the panels) and the smallest overlap between neighbouring frames:
"2 × 2 mosaic · 7.01° × 4.67° · 6h 40m planned · overlap at least
18.3 %". While that overlap is below half the overlap asked for the
caption warns ("overlap at least 6.0 %, under half the 15 % asked:
widen the overlap"), and when a gap opens it says so ("a gap of 1.3 %
opens between neighbouring panels: widen the overlap") (rp.md
§ Mosaics). The BFF draws the panels with `rp-targets`'
`Mosaic::panels`, the geometry `rp` derives them with ([rp.md
§ Mosaics](rp.md#mosaics)), from the centre as **Apply** stores it, so
the framing view draws the panels `rp` will image.

**The handles.** The frame to move, or the mosaic's grid, carries a
**+** just outside the middle of each of its sides, and beside it a
**−** wherever that side's column or row can go: a **+** adds a column
on its side (left or right) or a row (top or bottom), and a **−** takes
that side's column or row away. The sides are the grid's as rp numbers
it ([rp.md § Mosaics](rp.md#mosaics)), drawn at the train's angle: left
and right are the ends of the frame's width, the sensor's x axis, and
top and bottom the ends of its height, the angle taken within a
half-turn of north, so the top lies toward the north and the left toward
the east. A **+** on a single frame makes it a 2 × 1 mosaic (left or
right) or a 1 × 2 (top or bottom) at **Overlap**'s value, the frame its
anchor panel, number 1, and the new one panel 2; a **−** that leaves one
panel makes the mosaic a single frame. A **+** on a frame shrunk out of a
mosaic stored round an anchor panel gives it that panel's number again,
whichever it is, since the frames stored under it are the panel's until
**Apply**. rp takes 1 to 8 columns and
rows, and at least two panels for a mosaic, so a **+** shows while its
side's axis holds fewer than 8 panels and a **−** while it holds more
than one; a single frame shows no **−**. On a 2 × 1 grid stored without
an anchor panel the handles read **+** on every side and **−** on the left and
right; one grown from a single frame shows no **−** on its anchor's
side. A **−** that rp would refuse is not drawn either (rp.md
§ Mosaics), the panels' frames read from `get_target`'s `light_frames`
for each panel, every Light frame under its slug, as rp's refusals
count them, whether or not a goal counts it:

- none on a side whose column or row holds a panel that has frames;
- none where it would leave one panel that has frames and is not the
  anchor panel, as shrinking a mosaic stored without one to its imaged
  panel would;
- none on the side whose column or row holds the anchor panel, which
  stays at the target's centre while the grid grows and shrinks round
  it, so a mosaic with an anchor shrinks to its anchor and never past
  it.

A fold keeps to the same rules, by the frames rp counts as it folds, so a
**−** pressed as its panel's first frame lands takes nothing away. While
the panels' frames cannot be read (rp does not answer, or answers no
panels) every panel the target is saved with counts as having frames, so
a **−** takes away only what the operator has added since the view
opened, and the readout says why: "The target's frames cannot be read: …".

**Panel numbers.** A panel a **+** brings in takes a number above
every one the grid holds, and the panels kept keep theirs, so a grown
grid's numbers need not run in order; the drawing numbers each panel
by its own. **Apply** sends them in the block's `numbers`, and the
anchor panel in its `anchor`, so the panels keep their slugs and their
frames (rp.md § Mosaics).

**The target's frames move with it.** When a single frame that has
frames is grown into a mosaic, **Apply** moves them into the anchor
panel's slug, and when a mosaic is shrunk to its anchor panel, back
under the target's (rp.md § Mosaics, Renaming the target's frames). The
readout says so before **Apply** does it, counting `light_frames`, the
frames that move, whether or not a goal counts them: "62 frames taken
· Apply moves them to panel 1 (m-31--p1)", or "· Apply moves them back
to m-31". It says so only of a move rp makes: not of a mosaic made
single while a panel other than its anchor panel has frames, nor of a
target with frames made a mosaic without an anchor panel, both of which
rp refuses and the handles do not make. A move rp refuses, a file another
program holds open among
them, comes back in the bar's banner as any refusal does, naming the
file, and nothing has moved. A grid applied while the night images the
target waits for the frame being taken and its follow-ups, up to an
exposure, since rp holds the target alone for it (rp.md § Mosaics);
while **Apply**'s request waits, the bar says "Waiting for the frame in
progress…" (the form's `htmx-request` class), over the top of the drawing,
which keeps its size, and **Apply** cannot be pressed again
(`hx-disabled-elt`). The words show for any request of **Apply**'s while
it is out, since the page cannot tell what rp waits for.

**The panels a press keeps stay where they are**, and only the new
column or row is new. A mosaic with an anchor panel, as every one the
handles grow from a single frame has, is laid out round it, the anchor
panel at the target's centre (rp.md § Mosaics), so a press moves
neither the centre nor any panel kept: they stay exactly where they
were. A mosaic stored without one, as `add_target` and `update_target`
can write it, is laid out round its own centre, and there a press moves the
centre half a step toward a **+** and away from a **−**, a step being the
spacing rp places
neighbouring panels at: the frame's width (or height) less the overlap,
along the frame's axis at the train's angle, as `Mosaic::panels` lays
the panels on the tangent plane at the mosaic's centre. Precisely, the
block of panels the press keeps has the same centre before and after
it. A **−** moves the centre to that block's centre, half a step from
the old centre toward the side kept: where rp's own 2 × 1 (or 1 × 2)
grid round the old centre places that side's panel. A **+** moves it to
the point from which the old centre lies half a step toward the far
side, the same half step taken back (by Newton's method, to under a
microarcsecond). So a **+** and a **−** on one side undo each other,
and a **−** that leaves one panel leaves the single frame where that
panel was. The panels kept stay put as far as rp's grid allows: its panels
lie a fixed step apart on the tangent plane at its centre, which the
press moves, and away from the equator the grid stands at the angle to
the north at its centre ([rp.md § Mosaics](rp.md#mosaics)), which turns
by about the move's right ascension times the sine of the declination.
On rig2's `main` (a 3.31° step at 15 %), a 2 × 1 grown to 3 × 1 keeps
its two panels within 10″ at the equator; at M 31's +41° the half step
turns the grid about 1.5°, and each kept panel moves about 2.5′, three
of the 16° survey image's pixels.

**A press is a readout.** `framing.js` adds each press to the form's
`handles`, the presses not yet folded in order, each `add-` or
`remove-` and its side (`add-right remove-top`), and asks for the
readout. The readout folds the drag and then each press, into the move
(`east` and `north`, through the same tangent planes) and into the
framing; answers `handles` empty, as it answers `dx` and `dy` at zero;
and draws the framing the presses leave. A press the framing cannot
take changes nothing: a **+** at 8, a **−** of a single frame, or a
**+** whose new centre the half step taken back cannot find, as it may
not within a few degrees of a pole. A form whose `handles` the readout
cannot read is answered `400`, as the rest of the form is. A press
changes the bar's grid, which lies outside the drawing the readout
answers, so the readout that folds a press answers it too
(`hx-swap-oob`): the grid's text with its `grid`, `numbers` and `anchor`
fields, or a blank `grid` for a single frame. A press that makes a mosaic
of a single frame, or a single frame of a mosaic, keeps
the part of the image the drawing shows: the readout draws through the
view the drawing showed, the zoom the form carries or the old framing's
own view, made a zoom as any zoom is, and answers it in the bar's `zoom`
(blank when it is the new framing's own view), so the frame a **+** makes
a panel keeps its place on the screen.
**Apply** and **Save as a new target** fold presses not yet read out,
as they fold a drag.

**The handles' size and keys.** Each handle takes a press across a
twelfth of the height the drawing shows, its disc a little smaller, so
it stays a fingertip wide at any zoom (54 CSS pixels in an iPad's
landscape drawing 650 pixels high), as a mosaic's panel numbers are
sized to the height shown. Each is a focusable button in the drawing
(`role="button"`, `tabindex="0"`, named for what it does: "Add a column
on the right", "Remove the top row"): Tab reaches the handles after the
drawing, Enter or Space presses the one with the focus, and the focus
stays on it as the readout answers the drawing afresh, or returns to
the drawing when the press leaves no such handle.

**Apply** (`POST /targets/{slug}/frame`) computes the new centre from
`east` and `north`, with any `dx` and `dy` and any `handles` not yet
folded in, as the readout would fold them, and sends `update_target`
the centre
(`ra_hours`, `dec_degrees`) — with no move, the saved centre exactly as
rp gave it, which `update_target` stamps `updated_by: "operator"` all
the same — and the `mosaic` block of a mosaic (`train_id` the
frame's train, `columns`, `rows`, `overlap_percent`, `numbers`, and
`anchor` for a grid that has an anchor panel), an explicit `null` for a
single frame of a target that is a mosaic, and nothing more for a single
frame of one that is not, or when the view has no frame; the framing is
the one the presses leave.
`numbers` goes with every write of a mosaic, one whose grid is as it was
included: a block without it numbers its cells in order, which gives the
frames of a panel numbered otherwise another place, and which rp cannot
tell from a move when that panel alone has frames. Without the script the view renders, nothing moves,
and **Apply** saves the saved centre unchanged.
Success answers `nav-up` to `/targets/{slug}` (`HX-Trigger`) with
`HX-Reswap: none`, so the browser goes back to the review page, which
draws the new framing ([Navigation and the browser's
history](#navigation-and-the-browsers-history)). A refusal
comes back into the bar's banner with rp's message
("rp refused the framing: …"), and an rp that cannot be reached with
why; nothing else is swapped, so the frame stays where the operator left
it. While the banner says something it takes a line of its own under the
bar's controls, as wide as the bar, so a long refusal and its **Save as
a new target** read whole at any width; empty, it takes no room, and
**Cancel** and **Apply** keep to the end of the controls' line. Where a
new target is the way round a refusal, the view offers it
([rp.md § Mosaics](rp.md#mosaics)):

- A target cannot become a mosaic whose new panels' slugs already hold
  frames, as a deleted mosaic's panels leave them, or name a target of
  their own; and a mosaic cannot drop a panel that has frames,
  nor become a single frame while a panel other than its anchor panel has
  frames, since frames would stop counting, which an **Apply** meets when
  the frames land after its drawing. A single frame the handles grow
  keeps its frame as the anchor panel, its frames moved into the panel's
  slug, so they count on (above). rp names a new target beside the original as
  the way round in each of these refusals, and the banner then offers
  **Save as a new target**, which posts the form to
  `/targets/{slug}/frame/new` and creates the framing as a new target
  beside the original, its frames kept with it: `add_target` with the
  new centre and a mosaic's `mosaic` block, with its
  `numbers` and `anchor` as **Apply** sends them, so the new target's
  panels lie where the drawing shows them, and the original's goals, angle, notes, `scheduling` and `grading`, and
  `active` as the original has it, so a pending import's framing stays
  pending. Its display name is the original's, a " mosaic" or
  " single" it ends with and the number after it left off, with
  " mosaic" (or " single" for a single frame), followed by " 2", " 3"
  and on until its slug (`TargetSlug::from_display_name`) names no
  target `list_targets` reports, so the add always creates and never
  edits another target in place; a `created: false` answer is reported
  as an error. A name rp passes over, because its slug or its panels'
  slugs already hold a deleted target's frames or name a target of its
  own, gives way to the next, up to eight names. An active original is then paused
  (`update_target {active: false}`), and the answer is
  `nav-replace` to `/targets/<new>?framing=new` (`HX-Trigger`), with
  `&paused=<original>` when it paused one, and `HX-Reswap: none`: the
  new target's page opens in place of the framing view. When the add succeeds and the pause fails, the
  banner says so, linking the new target: the new target exists and
  the original is still active. The new target carries no
  `catalog_ref`, since `add_target`'s coordinate form takes none.

**Cancel** is a link up to the review page (`data-up`); it writes
nothing, and the framing view leaves the history. So does the link back
to the review page that the view offers when it cannot be drawn.

#### The wider survey image

The survey image is the instance's field, 16.0° × 10.7° on rig2, which a
mosaic of `main` at 10 % overlap passes at 4 × 4 round the target, and a
grid grown round its anchor panel at its second new column to one side.
So once the drawing reaches past the survey image, the framing view
takes a **wider survey image** and draws it under the survey image
([target-framing.md](../plans/target-framing.md) D19–D22).

**What it is.** A frame of the same `sky-survey-camera` instance,
pointed at the saved centre, the survey image's tangent point (the
form's `ra_hours` and `dec_degrees`), at rotation 0, at four times the
survey image's field (`POST /sky-survey/field` with four times the
image's width in degrees, the form's `width` × `scale_x` ÷ 3600, at
most 180°), so the survey image scaled up
four times at the instance's pixel count: 64.0° × 42.6° on rig2, 192″ a
pixel, `main`'s frame 73 pixels across. Both images are gnomonic round
the one tangent point, north up, so the drawing places the wider one
under the survey image by a scale alone, exactly: a rectangle of the
survey image's pixels four times its size round its centre, which is
the widest view. The drawing therefore stays in the survey image's
pixels: `dx`, `dy`, `zoom`, the readout's projection and **Apply** are
as they were, nothing in flight is carried across when the wider image
arrives, and the survey image stays on top, at its own sharpness, as
far as it reaches. A frame whose extent is not four times the survey
image's on each axis, to within a pixel of the survey image (the
instance's optics changed since the survey image was taken), is not
drawn, and the view says why (below).

**One stretch for both images.** The wider image is rendered at its own
size, at most 2400 pixels wide, as the survey image is, and at the survey
image's stretch, so the sky's brightness runs on across the survey
image's edge without a step. A black and white one is stretched between
the levels the survey image's PNG was stretched between, which the form
carries in `levels` ([`rusty-photon-preview`](../crates/rusty-photon-preview.md)'s
`render_png_with_levels`): the same survey value is the same grey in
both images, where a stretch of the wider image's own percentiles, over a
field sixteen times the area and its brighter and darker plates, would
draw the same sky lighter or darker. A colour one is drawn under the
crate's fixed gamma curve, as the survey image is, which takes no levels.
The levels ride in the form, as the image's projection does, so the
wider image matches the survey image the page shows without the BFF
taking or keeping that frame again. A black and white wider image asked
for without `levels` (the survey image was in colour, and the instance's
survey changed since) is stretched by its own percentiles, as any survey
image is; a `levels` the request cannot read is answered `400`.

**When it is taken.** On its own (D21): the view as it opens, or the
readout after it, that finds the view it draws, the zoom or the framing's
own view, or the frame or grid with its handles (the margin a tenth of the
height drawn), reaching past the survey image asks for it, once per
page, and nothing in the bar asks for it. So a view that opens on a
saved mosaic wider than the survey image takes the wider image at once,
as a readout would. The form carries its state in `wider`: blank until
the view or a readout asks, then `asked`, `held` or `failed`. A `wider`
that is none of these, nor `none`, is a form the readout cannot read,
answered `400`. It lies
in `#framing-wider`, a slot in the form outside the drawing the readout
answers, so a readout neither drops a request in flight nor asks again.
The view starts it at `none`, which asks for none, where the wider image
would not come:

- over the plain field, since the camera that could not give the survey
  image would not give a wider one, and the plain field already covers
  the widest view;
- over a survey image whose instance's backend, as `GET
  /sky-survey/survey` reports it, is not hips2fits, or could not be
  read. SkyView gave no answer to a 28° cutout within five minutes
  (target-framing.md D20), and the camera takes one frame at a time, so
  every frame queued behind such a request would wait for it.

**How it arrives.** The readout that asks answers the slot out of band
(`hx-swap-oob="outerHTML"`), and the view that asks draws it so:
`wider` at `asked`, the loading animation with "Taking a
wider survey image…", and its request, `hx-get
/targets/{slug}/frame/wider` with the form's view fields
(`hx-include="closest form"`), `hx-trigger="load"`, `hx-swap="outerHTML"`
of the slot. The answer is the slot again, `wider` at `held`, with an
SVG of its own that defines the wider image as `#framing-wider-image`,
its PNG placed in the survey image's pixels. Every drawing draws `<use
href="#framing-wider-image">` above the plain field and under `<use
href="#framing-image">`, so the wider image shows in the drawing on the
screen as soon as the slot holds it, and in every drawing a readout
answers after, without being sent again; until then the reference draws
nothing, and the plain field shows. The answer also asks for the readout
again once the slot is swapped in (`HX-Trigger-After-Swap:
{"readout":{"target":"#framing-stage"}}`), queued as any readout is, whose
answer draws the readout's lines for the wider image. It is the trigger
htmx fires after the swap, not `HX-Trigger`, which htmx fires as the
answer arrives, before the swap: a readout asked for then would be sent
the slot's `wider` at `asked`, and answer the lines for a view without
the wider image. Meanwhile the view works as before:
a drag, a press, a zoom and **Apply** neither wait for it nor change it.
A target's wider image is a survey cutout of its own, which hips2fits
answers in seconds and SkyView may not answer within
`survey_camera.timeout` (target-framing.md D20); it lands in the
instance's cache and among the frames the BFF keeps, by pointing and
field, so the next framing view of the target has it at once.

**When it cannot be had.** The answer is the slot with `wider` at
`failed`, and why, in the sky's words ("The wider survey image could not
be had: …"), with **Retry** (`hx-get /targets/{slug}/frame/wider`,
`hx-target="#framing-wider"`, the same include) for the reasons the
survey image's **Retry** is offered for. Past the survey image the view
stays the plain field. A request the connection loses shows the state a
placeholder's lost request shows ([Waiting for the survey
image](#waiting-for-the-survey-image)), with **Retry**.

**The readout's lines.** A mosaic that reaches past the survey image
needs no line while the wider image holds it. While the view has no
wider image, the readout says "The mosaic reaches beyond the survey
image, which shows it as far as it reaches."; once it has one, a mosaic
that reaches past it, and so past the widest view, reads "The mosaic
reaches beyond the wider survey image, which shows it as far as it
reaches." A view at `none`, over the plain field or a survey image from
an instance the view takes no wider image round, says "The mosaic
reaches beyond the image, which shows it as far as it reaches.", since
there may be no survey image to name.

**The review page** keeps the survey image alone: its sky and the
targets list's thumbnails draw a mosaic wider than the image as far as
the image reaches.

#### Suggest exposures

**Suggest exposures**, in the framing view's bar, opens a panel that asks
[`exposure-model`](exposure-model.md) what goals the target needs to be
imaged for a total time at a ratio across the filters
([exposure-model.md § `recommend_exposures`](exposure-model.md#recommend_exposures-train_id-target-total-ratio-binning-first_night)),
shows what it answers, and writes the goals the operator accepts.

**Reaching the provider.** `recommend_exposures` is `exposure-model`'s,
which `rp` serves through its catalog
([rp.md § Plugin-Provided Tools](rp.md#plugin-provided-tools)), so the
BFF calls it at the one `rp` it already knows, as it calls
`calibrator-flats`' tools: no key of its own in the configuration, and no
credential but `rp`'s, which stays in the BFF.

**The button is there only where the tool is.** `exposure-model` is
optional. As the view is drawn, the BFF asks `rp` for its catalog
(`tools/list`), beside the survey frame; a catalog without
`recommend_exposures` draws no button, as a configuration without
`pier-cam` draws no link to it, and so does a rig with no imaging train.
A catalog is fixed while `rp` runs, so the button never outlives a
registration but across a restart of `rp`; a panel or a suggestion asked
of an `rp` that no longer has the tool says so (below).

**The panel** (`GET /targets/{slug}/frame/exposures`) is drawn into
`#framing-exposures`, an element of the view outside its form, since a
form holds none. It lies over the right of the window, at most 560
pixels wide and as wide as the window when that is narrower, and scrolls
within itself. It covers the end of the bar, where **Cancel** and
**Apply** stay together at any width, wrapped to a line of their own or
not, so the framing's **Apply** and the suggestion's are never pressed for
one another. It names the
target and the train, the frame's own (a mosaic's train, else the first
imaging train), and holds a form:

- **Total integration** — a humantime text input (`9h`, `7h 30m`), over
  all the filters. A mosaic is asked for as a whole, by its own slug, and
  its total is each panel's: the field reads **Total integration, each
  panel**, and the panel says how many panels take it.
- **Ratio** — a whole number of parts for each filter of the train's
  wheel (`get_train_info`'s `filters`), in the wheel's order, which is
  the order the suggested goals are in. A filter left blank or at 0 is
  left out. The parts open on L 4, R 1, G 1 and B 1, each where the wheel
  has it, matched by name as the list's filter colours are
  ([The inbox page](#the-inbox-page-get-targets), *Filter colours*), with
  the wheel's other filters blank; on a wheel with none of the four, on 1
  for each of Ha, OIII and SII; and on a wheel with none of those either,
  on 1 for every filter.
- **Suggest** (`hx-post /targets/{slug}/frame/exposures`), whose answer
  lands in `#exposures-answer` under the form, so what was typed stays.
  The provider reads the target's frames before it answers; meanwhile the
  form says "Working it out…" beside the loading animation, and
  **Suggest** cannot be pressed again.
- **Close** (`GET /targets/{slug}/frame/exposures/none`), whose empty
  answer takes the panel away. It writes nothing.

A train without a filter wheel has no ratio to give: the panel says so
in place of the form.

**What asking changes.** No goal and no hardware. `recommend_exposures`
does keep the target's highlights, what its frames or the catalogue say of
its brightest part and its stars, in its own store and publishes them to
`rp`, whose planner chooses each pass's sub by them, so **Suggest**
is a `POST` and is sent only when it is pressed: opening the panel calls
no tool of the provider's.

**The framing it is worked out for** is the one `rp` holds, since the
provider reads the target from `rp`. **Suggest** sends the framing view's
form too (`hx-include="#framing-form"`), and when it holds a move or a
grid not yet applied, the answer says that the suggestion is for the saved
framing. The stars in the field are what a move changes, and so the goals
for star cores; the sky and the target's brightness are the target's.

**The answer** opens with the total and what it is asked for, and the
provider's `warnings`, if any. When the target's highlights were not
published (`published: false`), it says that `rp`'s planner does not have
them. Then a card per filter, in the ratio's order:

- **The filter and its share** of the total: "L · 5h 0m".
- **Its goals**, each in the words of the targets list's titles: "5h L 1x1
  · fallback sub 30s · High Gain Mode 16BIT · gain 56 · offset 30", and a
  fixed goal headed **Star cores**: "36 × 100ms L 1x1 · High Gain Mode
  16BIT · gain 56 · offset 30". A mosaic's are each panel's.
- **Sky** — the electrons a second a pixel collects of it, and whether
  that is the target's own dark level, over how many frames, or a typical
  one over other targets, with the camera mode it was measured in when
  that is another than the goal's.
- **Read noise** — the swamp factor against the one the provider aims at,
  and what the read noise adds to a frame's noise: "swamp factor 11.7, 10
  asked · adds 4.2 % to a frame's noise".
- **Target** — what its brightest part and the sky fill of the camera's
  usable well in one sub, and the exposure that clips: "fills 18 % of the
  well in a sub · clips after 2m 48s", or, past the well, "clips", in the
  colour of a warning; measured on how many of the target's frames, or
  from the catalogue. The provider estimates only a galaxy's or a globular
  cluster's, so a nebula has none until its first frames are read, and the
  line reads "its brightness is not known, so it limits no sub", neither a
  warning nor an estimate.
- **Stars** — how many clip in a sub, the magnitude they are brighter
  than, and the brightest by name; counted on the target's frames or from
  the catalogue.
- **Overhead** — the share of an hour it takes, and the frames an hour
  holds.
- **Why** — the provider's `reasons`, one line each.

**An estimate reads as one.** A figure that rests on the catalogue, on a
typical dark level or on a dark level measured in another mode carries an
**estimate** mark beside it. A brightness measured on the target's frames
carries none, whichever mode they were in, because it holds in every mode.

**A filter the model has no sky for** has no goal: its card shows its
share and says that its camera mode and sub are the operator's to set, in
the goals editor, with the provider's reason. Applying the others leaves
the target's goals in that filter alone.

**Goals the target has.** `set_goals` replaces the whole set, so under
the cards, when the target has goals, the answer lists every one of them
with its progress and a **Keep** box, and applying keeps the ticked ones
and drops the others:

- A goal in a filter with suggested goals is unticked: the suggestion
  stands in its place, as a filter imaged in two modes needs flats and
  darks for both. A goal in any other filter is ticked.
- Each line says what becomes of its goal, "stays" or "goes", as its box
  stands (a `:checked` rule, so it follows the box with no request). A
  goal with good frames says how many, and one that goes says where they
  count: "counting toward the suggested goal" when it names the binning,
  readout mode, gain and offset of a suggested one, "counting where taken
  at the suggested settings" when it leaves any of the three settings
  unset and names no other, and "counting toward no suggested goal" when
  it names another, or is of a filter nothing is suggested for. A time
  goal counts frames of any exposure ([rp.md § Goal
  forms](rp.md#goal-forms)), so the exposure matters only beside a star
  core's.
- A ticked goal beside a suggestion in its own filter is sent as asked,
  and `rp` refuses a pair that could count the same frame.

**Apply these goals** (`POST /targets/{slug}/frame/exposures/goals`)
writes them with `set_goals`, the call the goals editor's **Save**
makes, so they are goals like any other: the operator edits them in the
goals editor, and the target is the operator's from then on ([The review
page](#the-review-page-get-targetsslug), *Editing claims the target*).
Nothing is written before it is pressed. The order is the target's: a
filter's suggested goals take the place of its first goal, followed by
those of its goals that are kept, and a filter the target had no goal in
comes after, in the ratio's order, so goals in one filter lie together
and the planner's filter changes stay few. The goals kept are sent as
`rp` holds them, field for field.

- **The form carries what it showed**: the suggested goals and the
  goals the target had (`held`). Applying reads the target again, and
  when its goals are no longer those shown, a save in another tab
  between, nothing is written and the panel says to ask again, so no
  goal is dropped that the list did not show.
- **A refusal** shows in the panel, above the button, in `rp`'s words:
  "rp refused the goals: …", for a file naming pattern without the
  `{readout_mode}`, `{gain}` or `{offset}` the goals name, or two goals
  that could count the same frame. The suggestion stays, its boxes as
  they were, so another choice can be sent.
- **Saved**, the answer gives way to "Goals saved." with every goal the
  target now has, the filters that still need one, and a link up to the
  review page, whose goals editor holds them. The framing view stays as it
  is, a move not yet applied included, and draws its readout again
  (`HX-Trigger-After-Swap`), whose planned integration is the goals'.
- With no goal suggested in any filter there is nothing to apply, and no
  button.

**When there is no suggestion**, the answer says what is missing, with
nothing to apply:

| What happened | What the panel says |
|---|---|
| `rp` does not have the tool, or the provider does not answer | that `exposure-model` is not registered in `rp`'s `plugins`, or not running, or `rp` cannot be reached, and the detail, which says which |
| No mode of the camera is measured | the provider's message, and that `characterize_mode` measures the camera's modes by day, behind the closed cover |
| The camera lists no `dark_exposures` | the provider's message, and that the sub lengths are chosen from the ones `rp`'s configuration lists for the camera |
| Any other refusal | the provider's message |
| A total left blank, parts that are no whole number, or no filter given any | which, before anything is asked of `rp` |
| An answer the BFF cannot read | that it cannot be read, and the detail |

**When the connection ends before the answer** (a dropped network, the BFF
restarting), there is no answer to draw, so the page says it itself. Each
of the panel's two forms holds a banner the stylesheet hides, and shows it
from htmx's `htmx:sendError` until the form asks again. **Suggest**'s says
that the suggestion did not arrive and to press it again, over an earlier
suggestion, which stays; **Apply these goals**' says that the goals may be
saved or not and that the review page shows which the target has. The
button can be pressed again.

#### The framing script

`framing.js` is one of the BFF's two hand-written scripts, embedded like
the htmx bundle (`/assets/framing.js`) and loaded only by the framing
view. Dragging needs pointer positions between events, which htmx's
declarative swaps do not carry. The drawing arrives after the page,
swapped in for its placeholder and again for each **Retry**, so the
script makes a drawing draggable as htmx loads it: on htmx's
`htmx.onLoad`, which hands it each piece of content htmx loads, the
page itself first, it takes the `#framing-stage` the content holds, if
any, and makes it draggable once, keeping the stages it has made so.
It is small and holds no geometry of the sky. It listens for Pointer
Events on the drawing, which it focuses, and keeps the pointers that
are down on it, each captured on the drawing but one on a handle
(`touch-action: none`, so one finger drags rather than scrolls and two
zoom the drawing rather than the page):

- **One pointer drags.** A mouse's left button, a finger or a pen,
  alone on the drawing, drags the frame: the script converts the
  pointer's position to image pixels with the drawing's own screen
  transform (`getScreenCTM`), which carries the zoom, translates the
  frame's group — the frame, or a mosaic's panels and their numbers —
  by the drag, writes `dx` and `dy`, and fires the readout (an htmx
  `readout` event on the drawing) at the end of a drag that moved.
- **A second pointer ends the drag where it began.** The frame goes back
  to where it was when the first pointer went down, `dx` and `dy` to
  what they held then, and no readout is asked, so a pinch never moves
  the frame, however far the first finger went before the second
  landed.
- **Two pointers pinch.** The script scales the drawing's `viewBox` by
  the change in the pointers' distance and keeps the point of the image
  that was under their midpoint when the second went down under their
  midpoint, within the drawing's `data-widest` and `data-min-width`. When
  either lifts it writes the zoom into `zoom` and fires the readout,
  which draws the compass, the scale bar and the panel numbers for it.
  A pointer left down after a pinch drags nothing until every pointer
  has lifted, and a second pointer landing beside it begins a new pinch.
  A third pointer is ignored. A pointer the browser never reports
  lifting is forgotten when the next primary pointer of its kind goes
  down, since a pointer is primary only while no other of its kind is
  down.
- **A pointer on a handle drags nothing.** It goes down uncaptured,
  and the handle is pressed by its click, as a button is, the pointer
  let go over it; a pointer let go elsewhere presses nothing. A second
  pointer landing while it is down begins a pinch, as beside a drag:
  the script captures both, and the handle's click that may follow is
  not taken as a press.

A press of a handle, by its click or by Enter or Space while it has the
focus, adds the press to `handles` and fires the readout. **−**, **+**
and **Fit** in the bar, and `-`, `+` and `=` on the
focused drawing, zoom by a factor of two round the centre of the
drawing's view, or return it to `data-fit` with `zoom` blank, and fire
the readout; nothing zooms while a pointer drags the frame, and a key
pressed with Ctrl, Alt or Meta is left to the browser, whose own zoom
those are. The arrow keys nudge the frame and fire the readout after
each nudge. A nudge is 60″ (300″ with Shift) over the drawing's
`data-arcsec-per-px`, in pixels along the arrow's axis. A change of
overlap fires the same readout through htmx alone
(`change from:#framing-mosaic-controls`). The script relies on Pointer Events,
pointer capture, the SVG `viewBox` and `getScreenCTM`, which WebKit,
Gecko and Blink each implement; it uses no gesture events, which only
WebKit has, and none of the stylesheet's `:has()`.

The readout folds the `dx` and `dy` it was sent and answers them at
zero. A drag or nudge made while it is in flight is not lost: the script
notes the `dx` and `dy` each readout is sent (`htmx:configRequest`), and
when its answer swaps in, writes back what the form held beyond them and
moves the new frame by it, so the next readout, or **Apply**, folds it.
Nor is a press: the script notes the `handles` each readout is sent,
and writes back the presses the form held beyond them, which the
readout queued behind it folds into the grid the answer drew. When the
answer replaces a handle that has the focus, the script gives the focus
to the same handle in the new drawing, or to the drawing when it has
none. Nor is a zoom: once each answer swaps in, the script shows the zoom
`zoom` holds in the new drawing, made a zoom of its `data-widest`, and
writes back what it shows. The answer drew the zoom the readout was
sent, which the script had already kept within the widest view, so this
changes nothing unless the zoom changed while the readout was in flight
— the readout that zoom fired, queued behind it, then draws the
compass and the scale bar for it — or the answer to a press that made or
unmade a mosaic wrote it.
Everything about the sky — the projection, the panels, the overlap — is
the BFF's, in Rust, where it is unit-tested. Without the script the view
renders, nothing moves or zooms, and Apply saves the saved centre
unchanged.

## Flat training (`/flats`)

The operator surface for `calibrator-flats`' store
([calibrator-flats.md](calibrator-flats.md)): what each optical train
with a cover calibrator is trained at, whether each record still holds
for the camera, a delete for a record no night needs — one stamped
before its camera listed readout modes, or at a gain no goal uses any
more — and a form that trains new records with `train_flats`, which
runs in the background with its progress shown and a **Cancel**
([Training](#training-post-flatstrain)).

### Reads

The page reads three tools through rp's MCP endpoint, with the same
per-request `rp-mcp-client` sessions and the same required `rp` block as
the targets inbox ([Transport](#transport-the-bffs-first-mcp-client)):

- **`get_target_context`**, for its `trains`: every optical train, in
  configuration order.
- **`get_train_info`** per train, for its `calibrator_id`. A train
  without a cover calibrator takes no panel flats, and the page does
  not list it.
- **`get_flat_training {train_id}`** per listed train: its records,
  each judged against the train's camera (`trained`, `stale` with the
  changed fields, or `unknown` while the camera cannot be read), and
  the camera as rp reports it or why it could not be read.

The training form reads more beside them: `get_target_context`'s
`binnings` and `readout_modes` and each listed train's camera's
`get_camera_info` for its menus, each listed train's `get_train_info`
`filters` for its checkboxes, and `list_targets` for the settings the
active targets' goals use.

The flats tools are `calibrator-flats`', which rp serves through its
catalog ([rp.md § Plugin-Provided Tools](rp.md#plugin-provided-tools)),
so the BFF reaches them at the one rp it already knows.

### The page (`GET /flats`)

- **Happy path:** one section per listed train, in configuration order,
  headed by the train's id. Under the heading, the camera line: the
  camera's id, its `max_adu` and the readout mode, gain and offset it is
  in now; or, while rp cannot read it, that it could not be read, with
  `camera_error`, which is why every status below reads `unknown`. Then
  the records, grouped by binning, readout mode, gain and offset, the
  groups in that order, a group with no readout mode before the named
  ones. A group's heading names its settings — "1x1 · PhotoGraphic DSO
  16BIT · gain 30 · offset 30", a `null` setting as "no readout mode",
  "no gain" or "no offset" — and its table lists one row per record, in
  the order `get_flat_training` lists them: the filter ("—" for a
  filterless train's record), the exposure, the panel brightness, the
  median ADU, when it was trained (UTC, to the minute), and its status,
  with each changed field of a stale record.
- **Delete:** each group carries **Delete all** and each row
  **Delete**, both `hx-post` buttons to `/flats/delete` guarded by
  `hx-confirm`, naming the train, the filters and the settings, and
  saying that `take_flats` refuses those filters at those settings
  until `train_flats` runs for them again. The group's button names the
  group's settings, which deletes every record of the train at them;
  the row's adds the record's filter, empty for a filterless train's
  record, so a group that holds a filterless record beside filters'
  (a train that took flats without a wheel and then through one) loses
  only the row deleted.
- **Empty states:** no train with a cover calibrator — a card saying
  that no optical train has one, so none takes panel flats; a listed
  train with no records — a line in its section saying it has no flat
  training yet, and that `train_flats` records it.
- **Unavailable:** `get_target_context` or a `get_train_info` failing —
  rp down or unreachable — renders the honest card with **Retry** and
  the failure's detail, as the targets inbox does. A `get_flat_training`
  rp answers as a request failure — no `calibrator-flats` registered in
  rp's `plugins`, whose tool rp does not know, or the provider down —
  renders the same card, which names both causes; the detail says
  which. A train whose `get_flat_training` answers a tool error (a
  train without a camera) shows the error in its own section, and the
  other trains render.
- **Gate:** the flats tools are registered ungated
  ([calibrator-flats.md § Tools](calibrator-flats.md#tools)), so the
  page answers while conditions are unsafe, which is most of a day. An
  rp whose registration leaves them gated refuses them for safety
  while unsafe, and the page renders the unavailable card with rp's
  refusal as its detail.

### Deleting (`POST /flats/delete`)

The query names what the button names: `train_id`, `binning`,
`readout_mode`, `gain` and `offset`, a setting left out being `null`,
and `filter` for one record, empty for a filterless train's. The handler
calls `delete_flat_training` with those settings and, for one record,
`filters: [filter]`, `[null]` for an empty one, then
answers the refreshed page (the reads above, made after the delete),
under the address the page has:

- **Deleted:** a banner above the trains names the train, the settings
  and each filter whose record went, from the result's `deleted`.
- **Refused:** the provider's message in an error banner above the
  refreshed page — a record another delete removed first, or settings
  no record has.
- **Unavailable:** the unavailable card, as for the page.

### Training (`POST /flats/train`)

Each listed train's section carries a **Train flats** disclosure,
closed by default, holding the training form:

- **`binning`** — a menu of `get_target_context`'s `binnings`, `1x1`
  alone while it lists none (no imaging camera's binning is known yet).
- **`readout_mode`** — a menu of the train's camera's own
  `readout_modes` from `get_camera_info` while rp can read the camera,
  starting at the mode it is in; while it cannot (a camera powered off,
  which is most of a day), `get_target_context`'s `readout_modes`, the
  rig's imaging cameras' together, starting at the first of them the
  train's records name, and, when they name none, at a placeholder the
  operator must change, since the rig's list may hold only other
  cameras' modes. A **none** entry before them names `null`, for a
  camera without readout modes.

A value the form is filled with that its menu does not list (a group
trained in a mode the camera no longer lists, or before the camera's
list was recorded) is kept as an entry of its own, selected, so a
Retrain trains at exactly the group's settings.
- **`gain`** and **`offset`** — whole numbers; left blank, `null`, for
  a camera without that property.
- **`filters`** — a checkbox per name of the train's filter wheel
  (`get_train_info`'s `filters`), every one checked in a fresh form; a
  train without a wheel has none and trains its one filterless record.

Two ways fill it instead of typing:

- **Goal picks** — above the form, a pick for each binning, readout
  mode, gain and offset the active targets' goals name, naming the
  filters those goals name at it that the train's wheel holds and how
  many of them are untrained there ("2 of 4 untrained"): no record, or
  only a stale one, which `take_flats` refuses alike, while a record the
  camera cannot judge (`unknown`, the whole day on a rig with a power
  map) counts as trained; a setting
  none of whose filters the wheel holds, and a train without a wheel,
  offer no pick. A goal that leaves a setting unset is
  taken at whatever the camera is in, so it names nothing to train at
  and offers no pick; picks come in the order of their settings, as the
  record groups do, and a `list_targets` that fails leaves the form
  without picks. A pick asks for the form filled with
  those settings and filters (`GET /flats/train-form`) and swaps it in.
- **Retrain** — each record group carries a **Retrain** button that
  fills its train's form the same way with the group's settings and
  the filters it holds.

**Train** posts the form. One training runs at a time in the BFF: a
post while one runs answers its status card, saying another training
is running, and starts nothing. A gain or offset that is not a whole
number, or a wheel train with no filter checked, is refused in the card
before anything is asked of rp. Otherwise the handler starts the
training on a task of its own and answers its status card at once. The
task, under a train lease of its own (`ui-htmx-flats-` and 32 hex
digits, holder `ui-htmx: train flats`):

1. **Takes the lease** on the train (`acquire_train_lease`). A lease
   another workflow holds on it, the night's included, refuses it: the
   training fails with rp's refusal, which names that lease, and
   nothing has moved.
2. **Powers the train up.** It reads `get_power_map` and the train's
   devices (`get_train_info`), and when an output that carries one of
   them reads off, calls `power_up` for those outputs under the lease;
   the outputs it answers `switched` are the ones the training powers
   down again. An output already on, or one rp cannot read, is left as
   it is, and a rig without a power map skips the step.
3. **Trains** — `train_flats` with the form's settings and filters,
   under the lease, its `notifications/progress` relayed into the
   status card. A cancel already made by now skips this step, and a
   cancel made before step 2 skips that too.
4. **Puts things back** whatever the outcome: `release_train_lease`,
   then `power_down` of the outputs step 2 switched on (all of them it
   asked for, when `power_up` failed as a whole), under no lease. After
   a call that did not answer, the lease is not released but left to
   end at its idle window, a minute after calibrator-flats' last call
   under it, so the night cannot take the train while calibrator-flats
   still puts it back. A
   night that starts in between holds the train's devices, so the
   power-down is refused and the outputs are the night's. The outputs
   go down only once `train_flats` has answered, or was never asked:
   calibrator-flats answers after it has put the cover and the panel
   back ([calibrator-flats.md § Cleanup and
   cancellation](calibrator-flats.md#cleanup-and-cancellation)), but a
   cancelled call, or one whose connection was lost, answers nothing,
   and calibrator-flats may still be putting them back. Those outputs
   are left on, and the card says so.

The lease keeps the night from starting in between: its acquire is
refused while the training holds the train, and it tries again every
minute ([session-runner.md § The night's lease](session-runner.md#the-nights-lease)).
An unsafe transition, or a restart of rp, ends the lease; calibrator-flats,
under its caller's lease, then ends the training at its next call, and
step 4 runs.
Training commands no cooler, so its power-down warms nothing first, as
the night's end warms no camera it did not cool.

**The status card** (`GET /flats/training`) sits above the trains: the
train, the settings and filters, the step it is at, the latest progress
message ("Luminance: 120ms → median 31 840 ADU (target 32 767)") and
the time since it started, with **Cancel**. While a training runs, the
card asks for itself again every 2 s (`hx-trigger="every 2s"`); a
finished card carries no trigger, so the polling stops. Finished, it
names how long the training took and the outcome — each trained filter
with its exposure and brightness, each unconverged one with its best
exposure and median, the warnings, or the failure's message — and what
became of the outputs it powered up: powered back down, still on
because the power-down failed (with why), or left on after a cancel or
a lost connection; with **Show the records**, which loads the page
again. It stays until the next training starts; a restart of the BFF
forgets it.

**Cancel** (`POST /flats/training/cancel`) cancels the training's
in-flight call (`notifications/cancelled`); calibrator-flats puts the
cover and the panel back as its run ends, and step 4 leaves the lease
to its idle window and the outputs on, as above. A cancel before
`train_flats` was asked releases the lease and powers the outputs down
at once. A restart of the BFF while a
training runs drops its connection, which rp's proxy forwards to
`calibrator-flats` as a cancel; the outputs it powered up then stay on
and the lease ends at its idle window.

A form `GET /flats/train-form` cannot read rp for answers the
disclosure under its own id with the failure in it, so a later
**Retrain** or pick still has its target.

## Activity stream (`/stream`)

The narrative session view from the chosen mock
([`7-stream-fold.html`](../plans/ui-design/mocks/7-stream-fold.html)):
a single-column **event feed** telling the session's story newest-first, a
sticky **status strip** under the nav, and a **fold panel** (the CSS Grid
`0fr → 1fr` checkbox trick — no JavaScript) holding the equipment LED list.
All live behaviour arrives over one SSE connection driven by the vendored
[htmx-ext-sse] extension: the page declares `hx-ext="sse"
sse-connect="/stream/events"` once, and named `sse-swap` regions receive
server-rendered fragments — no hand-written JavaScript.

- **The feed** (`sse-swap="feed"` with `hx-swap="afterbegin"`): every rp event
  envelope renders as one card — severity dot (`*_failed` and
  `safety_changed:unsafe` are bad; `*_complete`/`*_settled` ok; `*_started`
  live; `stream_error`, `guide_stopped`, `guide_star_lost` and a
  `centering_iteration` whose frame did not solve warn), event
  title, payload-specific detail line (target coordinates, exposure
  duration, HFR, RMS error, error messages, a `guide_stopped`'s `reason`
  and the guider's `stop_reason` beside it, how long a guide star has
  been lost, …; a fractional number shows at most four decimals, and
  one that rounds to zero reads `0`, never `-0`),
  monospace timestamp, and the operation duration when `elapsed_ms` is
  present. Unknown event types render a generic card (event name + compact
  payload) so new rp events degrade gracefully rather than vanish.
- **The status strip** (`sse-swap` slots): the current-operation label
  (updated on `*_started` / terminal events), the last guide RMS (updated on
  `guide_settled`/`dither_settled`), and the safety chip (updated on
  `safety_changed`; it reads "unknown" until the first transition after
  page load — rp keeps no session, so there is no state to fetch at
  render). Slots are updated
  from **each event's own payload alone** — the proxy is stateless, so a slot
  a given event doesn't describe simply keeps its previous content.
- **The fold panel**: the equipment LED list, one LED per device in rp's
  roster, of every kind `GET /api/equipment` reports (the nine roster kinds
  and the singular mount), each labelled with rp's noun for its kind. It is
  fetched from `/stream/equipment` at render and re-fetched on an htmx timer
  (`hx-trigger="every 10s"`). rp's
  `equipment_changed` events do not drive it: they reach the feed as generic
  cards. The mock's guider graph and trend-chart cards need telemetry history
  rp does not expose ([Deferred](#deferred)).
- **Initial state**: the page renders the LED panel from
  `GET /api/equipment` (which is also how it learns whether rp is
  reachable); the strip's slots start empty and the feed fills from the
  SSE replay.
- **rp unreachable at page load**: the shell renders with an error banner in
  the hero; the SSE connection keeps retrying (below), so the page heals
  without a manual reload.

### The SSE proxy (`/stream/events`)

The browser never talks to rp (BFF pattern; rp also serves no CORS). The BFF
terminates the browser's `EventSource` and holds its own connection to rp's
`GET /api/events/subscribe`, translating JSON envelopes into HTML fragments:

- **Cursor passthrough.** The proxy forwards the browser's `Last-Event-ID`
  (set automatically by `EventSource` on reconnect) to rp as its
  `last-event-id`; a fresh page (no header) subscribes from cursor `0`, so
  rp's retained history (512 events) replays and populates the feed. The
  BFF keeps **no** stream state of its own — reconnect/replay correctness
  lives in rp, where it is already implemented and tested.
- **Frames.** Each rp envelope becomes up to two BFF frames: `event: feed`
  (the card) and the strip-slot frames it warrants. The **final** frame of
  each envelope group carries `id:` = the envelope's `event_seq`, so the
  browser's cursor only advances past an envelope it has fully received —
  a torn delivery replays that envelope (at-least-once; a duplicated feed
  card in that rare race is preferred over a silently missing one).
- **`stream_gap`** (rp signalling replay loss or a lagging consumer) renders
  as a feed divider card ("events were missed"), with no `id`, mirroring rp.
  The gap rp sends for a cursor from before its restart — its
  `oldest_available` at or below `requested_after`, which an eviction gap's
  never is — reads "rp restarted after event N".
- **rp's cursor frame** (an `id:` alone) is forwarded as an `id:` alone,
  which the browser's `EventSource` records and dispatches nothing for, so
  the browser's cursor follows rp's. rp sends it after the replay, so every
  envelope before it has been delivered in full. rp numbers its events from
  1 on every start, and answers a cursor from before a restart with a
  `stream_gap`, so without the forwarded cursor a restarted rp that had
  emitted nothing yet would draw that divider on every reconnect.
- **rp connection loss** (initial failure or mid-stream): the proxy pushes a
  status-slot fragment ("rp unreachable — retrying"), then **ends the BFF
  stream**. The browser's `EventSource` auto-reconnects with its cursor, so
  retry/backoff and replay come from the platform + rp rather than BFF state.
- **Keep-alive** every 15 s (axum `KeepAlive`), independent of rp's.
- **Shutdown.** Open SSE responses do not end on axum's graceful-shutdown
  signal ([axum issue 2673](https://github.com/tokio-rs/axum/issues/2673)),
  so the proxy
  select!s each stream against a service-wide cancellation token wired to the
  `ServiceRunner` shutdown — the same `sse_shutdown` pattern rp uses. The BFF
  therefore shuts down promptly (and flushes coverage in BDD) even with
  browsers connected.

## Configuration

The BFF has its own small config (it is not an ASCOM device), edited on its
[setup page](#setup-page) or in the file: the listening server, where rp is
(`http://127.0.0.1:11115` — the single-box default), and, optionally, where
`pier-cam`'s page is and the `sky-survey-camera` instance the survey image is
taken with. The `rp` target is
**required**: an rp-less BFF has no purpose, so a config without the block (or
with `"rp": null`) fails loudly at load. The default config, rp on this
machine, is correct for every install, so the service creates it on first
start ([CLI Arguments](#cli-arguments)) and no installer seeds it: the device
list is rp's equipment roster, not ui-htmx config. A `drivers` map, a retired key,
fails loudly at load the same way (`deny_unknown_fields`, as sentinel's
retired `services` map does). The retired `sentinel` block is accepted and
ignored instead, with a warning at load. The BFF restarts no service
(Sentinel's dashboard does), but an install an earlier doctor wired carries
the block, and an upgrade runs no doctor, so refusing it would leave an
upgraded web UI down. It never reaches the setup page, and the page's next
save drops it. Doctor's `config.retired-keys` fix deletes both.
Every block
(`Config` and each nested target/auth struct) rejects unknown keys at
deserialize, so a typo or a key removed by a schema change fails loudly at load
instead of being silently ignored.

```jsonc
{
  "server": {
    "port": 11120,             // BFF listen port
    "bind_address": "0.0.0.0", // interface to bind (default: all interfaces)
    "tls": null,               // optional { "cert": "...", "key": "..." } — serves HTTPS when set
    "auth": null               // optional { "username": "...", "password_hash": "..." } — HTTP Basic on every route
  },
  // REQUIRED (a config without it fails at load); every field inside has a
  // default. The same block backs every rp transport — REST (equipment, SSE)
  // and the targets inbox's MCP client (base_url + /mcp, same auth + CA) —
  // and the nav's link to rp's setup page (base_url + /setup).
  "rp": {
    "base_url": "http://127.0.0.1:11115",    // rp's base URL
    "auth": null,                            // optional Basic credentials for rp
    "ca_cert_path": null                     // optional PEM CA for a TLS-enabled rp
  },
  // OPTIONAL: absent, the nav carries no Pier cam link.
  "pier_cam": {
    "url": "http://127.0.0.1:11134"          // pier-cam's page, which the nav links
  },
  // OPTIONAL: absent, the targets inbox draws its frames on a plain field.
  "survey_camera": {
    "url": "http://127.0.0.1:11116",         // the sky-survey-camera instance's base URL
    "device_number": 0,                      // its Alpaca camera device
    "auth": null,                            // optional Basic credentials, as rp.auth
    "ca_cert_path": null,                    // optional PEM CA for a TLS-enabled instance
    "timeout": "30s"                         // one frame's limit, pointing to read
  }
}
```

The `pier_cam` block names `pier-cam`'s page, which the nav links as **Pier
cam** ([Routes](#routes)); the BFF never requests it. A file without the
block, with `"pier_cam": null` (the spelling the other optional blocks take
for unset), or with a block without `url`, draws no link, and the BFF writes
no block while `url` is unset. The block is not an `Option` in the code,
which the setup page would name as edited in the file, so that the page
draws `url` as a field; its deserializer reads `null` as the block unset. `url` is checked as the file is read: it must be
an `http` or `https` URL, and carry no credentials, since the link is drawn
on every page and the browser answers `pier-cam`'s login itself. A refusal
names `pier_cam.url` and does not echo the address. The file keeps the
address as written, trimmed; the link ends its path in `/`.

The `survey_camera` block names the
[`sky-survey-camera`](sky-survey-camera.md) instance [the survey
image](#the-survey-image) is taken with. `url` must
be an `http` or `https` URL without credentials, which belong in
`auth`; `device_number` is a whole number, the camera's place among the
cameras the instance's server lists; `timeout` is a humantime
duration from 1 s to 120 s, long enough for a survey cutout the
instance has not cached. A value outside these fails at load, naming
the key. Absent or `null`, or without `url`, the inbox draws every
frame on a plain field. As with `pier_cam`, the block is not an
`Option` in the code, so that the setup page draws its fields; the BFF
writes no block while every key is at its default. The instance is the
BFF's alone, since the BFF repoints it for every frame: it is not a
camera of rp's roster.

The `server` block is the shared `ServerConfig` from
`crates/rusty-photon-server-config`: `port`, `bind_address`
(default `0.0.0.0`), and optional `tls`/`auth`. Absent `tls`/`auth` — the
default — means plain, unauthenticated HTTP. When `auth` is set, HTTP Basic
credentials are required on **every** route (`/health` and `/setup` included);
when `tls` is set, the BFF itself serves HTTPS with the named certificate/key
(enabling `auth` without `tls` logs a cleartext-credentials warning).

### CLI Arguments

| Argument | Description |
|----------|-------------|
| `-c, --config`     | Path to the BFF configuration file. If omitted, the path resolves to the platform config directory (`~/.config/rusty-photon/ui-htmx.json` on Linux, `%PROGRAMDATA%\rusty-photon\ui-htmx.json` on Windows) and is created with `Config::default()` on first start (binds `0.0.0.0:11120`, rp at `http://127.0.0.1:11115`). An explicit `--config` naming a missing file stays a hard error. |
| `--port`           | BFF listen port (overrides `server.port`; the setup page shows the field pinned and never saves it). |
| `-l, --log-level`  | Log level: trace, debug, info, warn, error. |
| `--service`        | Hidden: run as a Windows service (passed by the Windows service control manager; no-op on other platforms). |

`ui-htmx doctor [--config <file>] [--json]` diagnoses this service's own
config read-only without starting it — see
[doctor.md §Per-service doctors](doctor.md). Top-level flags cannot be
combined with the subcommand (the mixed form would silently ignore them).

## Security

- **The BFF holds rp's credential** in its own config, never in a page. It
  authenticates with HTTP Basic auth and trusts the Rusty Photon CA via
  `rusty-photon-tls` — the same client construction `sentinel` uses. Its setup
  page draws `rp.auth` as edited in the file, so the password never reaches the
  browser.
- **The MCP leg follows `rp-mcp-client`'s credential policy.** The targets inbox's
  `rp-mcp-client` presents `rp.auth` as HTTP Basic **only over verified
  HTTPS**: an `https` base URL, verified against `ca_cert_path` when it is
  set and against the platform roots when it is not. A plain `http` base
  URL connects unauthenticated with a loud warning — plaintext
  credentials never travel over cleartext. On the single-box plain-HTTP
  default this matches rp's own unauthenticated default.
- **BFF-side TLS/auth is the shared server shape.** `server.tls` serves the UI
  over HTTPS and `server.auth` puts every route (`/health` included) behind
  HTTP Basic auth — the same `rusty-photon-tls`/`rp-auth` stack every other service uses.
  Absent both — the default — the BFF serves **plain unauthenticated HTTP** on
  `0.0.0.0:11120`, so on a shared network either enable `tls` + `auth` or set
  `bind_address` to `127.0.0.1` and reach it via an SSH tunnel. Enabling `auth`
  without `tls` logs a warning: credentials would travel in cleartext.
- **The link to `pier-cam`'s page carries no credential.** The browser answers
  `pier-cam`'s own Basic auth on `pier-cam`'s page, and a `pier_cam.url` that
  carries `user:pass@…` fails at load, since every page draws the link.
- **The survey camera follows `rp-mcp-client`'s credential policy.**
  The BFF presents `survey_camera.auth` only over verified HTTPS, as it
  does `rp.auth`, with `rp-mcp-client`'s own policy function. Its setup
  page draws `survey_camera.auth` as edited in the file, bound to the
  camera's address and CA. The BFF sends nothing off the site; the
  `sky-survey-camera` instance fetches its cutouts from NASA SkyView or CDS hips2fits, as
  configured, so a target's coordinates leave the site through it, and a rig that
  must not send them configures no `survey_camera`.
- **The setup page refuses a cross-site save.** Its `POST` is accepted only
  from the page itself (the shared crate's origin check), so a page on another
  site cannot write the BFF's config through a browser holding its credential.
- **The flat-training page refuses a cross-site post too.** Training moves
  the cover, the panel, the wheel and the camera and can switch power
  outputs, and a delete removes records, so `POST /flats/train`,
  `POST /flats/training/cancel` and `POST /flats/delete` pass the same origin
  check and answer `403` with its reason otherwise.

## Scope

### In Scope

- **The activity stream**: the feed + status strip + fold panel from the
  chosen mock, live over the SSE proxy with cursor passthrough, `stream_gap`
  rendering, rp-unreachable self-healing, and the shared-nav night-vision
  toggle.
- **The targets inbox**: pending/active listing with each target's
  frame thumbnail over the survey image, frames by filter, integration and status, provenance
  and stale-goal flags, each target's night and the live **Imaging now**
  pill, the chips, search and sort and tonight's order, the per-target
  review form (goals editor, tri-state position-angle field,
  activate/pause/discard), all driven through
  `rp-mcp-client` per-request sessions (see
  [Targets inbox](#targets-inbox-targets)).
- **Framing on the sky**: the review page's survey image with the
  imaging train's frame at the train's angle, or a mosaic's panels, the
  framing view that moves a target and makes it a mosaic (or saves the
  framing as a new target beside it), and the goal chips with their
  menus and progress (see [The review
  page](#the-review-page-get-targetsslug) and [The framing
  view](#the-framing-view)).
- **Suggest exposures**: from the framing view, the goals
  `exposure-model` recommends for a total time and a ratio across the
  filters, with what they rest on, and applying them beside the goals
  the operator keeps (see [Suggest exposures](#suggest-exposures)).
- **The flat-training page**: each train with a cover calibrator, its
  records grouped by binning and settings with their verdicts, a
  delete for a record or a group, and training new records in the
  background — goal picks, **Retrain**, the power-up and power-down
  around it, progress and **Cancel** — through `calibrator-flats`'
  tools in rp's catalog (see [Flat training](#flat-training-flats)).
- **The navigation's link to rp's setup page** with the loopback host rule,
  and **the BFF's own setup page** (see [Setup page](#setup-page)).
- **The navigation's link to `pier-cam`'s page** when the configuration names
  it, by the same host rule (see [Routes](#routes)).
- **BFF-side TLS + HTTP Basic auth** via the shared `server` block
  (`rusty-photon-tls`/`rp-auth`, wrapping the whole router — see
  [Configuration](#configuration) and [Security](#security)).
- Dark theme reusing the mock CSS tokens; assets embedded via `include_str!`
  (CSS + the HTMX bundle + the SSE extension + `framing.js`); no npm, no WASM.
- Plain-axum lifecycle under `rusty-photon-service-lifecycle::ServiceRunner` with
  graceful shutdown (SSE streams end on the shutdown token); prints
  `bound_addr=<host>:<port>` on bind (for BDD port discovery).

### Deferred

- **Telemetry charts** — the mock's guider graph and HFR/temp/sky/dew trend
  cards need telemetry history rp does not expose; the fold panel ships with
  the equipment LEDs, and the strip carries the last guide RMS from
  `guide_settled`/`dither_settled` events.
- **Image thumbnails in the feed** — `exposure_complete` links a document id;
  rendering pixels (`GET /api/images/{id}/pixels` ImageBytes → browser image)
  is a follow-up.
- **Targets-inbox follow-ups**: turning the frame in the framing view, for a
  train with a rotator; drawing where solved frames landed, from their
  documents' WCS; a choice of train for a target's frame or a new
  mosaic's panels on a rig with several imaging trains (the first
  imaging train frames both; a mosaic keeps its own `train_id`);
  per-target
  `scheduling` editing (a composite with replace-whole-object semantics —
  edited over MCP when needed); `grading` overrides (rp accepts them on
  `add_target`/`update_target`, but this form does not offer them);
  a suggestion of exposures at another binning than 1x1 or for another
  first night than tonight, which `recommend_exposures` takes;
  and a dedicated presentation for rp's `SafetyUnsafe` refusal in the
  unavailable card (the detail text carries it).
- **Flat-training follow-ups**: a training that outlives a restart of the
  BFF (a `session-runner` run), and a starting brightness on the form
  (training starts every filter at the panel's maximum).
- The **LCARS theme** and **i18n**.

## Testing Strategy

Follows [`docs/skills/testing.md`](../skills/testing.md).

### Three obligations, three layers

The BFF's interactivity is a declarative contract between the bytes the server
sends and the vendored `htmx.min.js`, with `framing.js`, the framing view's
drag and zoom, beside it there. Each script is the same file on every OS
and the browser engine is the operator's, so behaviour can differ between
server OSes only if the server's bytes do. The suite therefore proves three
obligations, each with its cheapest tool, and all of them inside the BDD
scenarios; the code and the feature files use these names:

| Obligation | Question | Layer | Runs on |
|------------|----------|-------|---------|
| **P1** — output correctness | Does the server emit the right markup and `hx-*` wiring? | **Layer A**: [`scraper`] DOM assertions, with request helpers that drive the BFF as htmx would | every OS, both build systems |
| **P2** — output OS-invariance | Is the browser-relevant output byte-identical on every OS? | **Layer B**: [`insta`] byte snapshots | every OS, both build systems |
| **P3** — output to behaviour | Does real htmx execute it — the swap lands, the poll stops, the click works — and where does each engine lay the page out? | **Layer C**: the `@browser` scenarios ([`thirtyfour`]) | Linux, in Gecko and WebKit, nightly; real Safari on macOS, weekly |

P3 shows once that a structure produces a behaviour, and P2 that every OS emits
that structure, so the behaviour holds on every OS without a browser on each. P1
proves the structure is the right one: P2 alone passes if every OS is wrong in
the same way.

### BDD Tests (Cucumber)

Like every other service, the BDD suite exercises the **real binaries end to
end**. Each scenario spawns the real `ui-htmx` process and, where it reads one,
a real **`rp`** (via `bdd_infra::rp_harness` — `RpConfigBuilder` + the
launcher; `bdd_infra::ServiceHandle` for both), and drives the BFF over HTTP,
asserting on the HTML it actually renders. There is no in-process router and no
stubbed client: the production REST, SSE and MCP clients reach rp for real, an
all-first-party stack with **no OmniSim dependency** but for the flat-training
page's training scenarios, whose `train_flats` needs a camera, a wheel and a
panel ([Flat-training BDD](#flat-training-bdd-flats_pagefeature)). The entry point therefore
uses `bdd_infra::bdd_main!` (child-process spawning, skipped under Miri):

```
bazel test //services/ui-htmx:bdd
```

**Assertions are DOM-based, and the helpers follow the htmx contract.** The
Then-steps parse each response with [`scraper`] (the Servo html5ever/selectors
stack browsers ship) and assert with CSS selectors — the stream page's
`sse-connect`/`sse-swap` wiring, the fold panel's `hx-get`/`hx-trigger` poll,
a target row's affordances — rather than `String::contains` substrings (which
mishandle attribute order and boolean attributes). The request helpers drive the
BFF the way htmx would: `submit_rendered_form` reads the enabled controls from
the **rendered** form and POSTs them to its own `hx-post` URL with the `HX-*`
header set (disabled fields are omitted, just as a browser omits them), and a
row button is followed by its own rendered `hx-post` URL. The goals editor's
controls are pressed the same way: a control's own `hx-get` with the values its
`hx-include` names (the goals card, the operator's edits applied), and the
answer swapped into the page as its `hx-target` and `hx-swap` declare — the two
swaps the editor declares, `outerHTML` of a chip or row and `beforeend` of
`#goal-rows`, and no other — each `<div>` it answers out of band filled with
what it answers (`hx-swap-oob="innerHTML"`), so the helper never models htmx at
large. This is Layer A, proving
the page's markup and `hx-*` wiring are correct (P1) without a browser; `scraper`
is a test-only dev-dependency and is never compiled into the shipped binary.

[`scraper`]: https://docs.rs/scraper/

**Byte-equivalence snapshots ride the same scenarios** (Layer B / P2). Selected
Then-steps also capture the response's exact bytes as committed [`insta`] goldens
under `tests/snapshots/` — the server's output is the *cross-OS-comparable*
artifact, since htmx swaps a fragment verbatim, so byte-identical output across
OSes implies identical browser behavior without a browser on every OS. rp's
OS-assigned `:0` bound port, which the navigation's link to rp's setup page
carries, is filtered to `<port>` (the only run-varying token); the rp-unreachable
card is *not* snapshotted (its detail carries an OS-specific connection-refused
string — the case where the P1 DOM check stands in for P2). Goldens are updated Cargo-locally (`cargo insta
review` / `accept`, then commit) and compared read-only under Bazel
(`INSTA_UPDATE=no`, goldens shipped via the `bdd` target's `data`); a runtime
resolver finds them under both build systems' layouts.

[`insta`]: https://insta.rs/

**Real-browser scenarios are opt-in** (Layer C / P3). `tests/features/browser.feature`
(tagged `@browser`) drives a real browser via [`thirtyfour`] and the engine's
WebDriver server to prove the one thing server-output layers cannot: that the
vendored `htmx.min.js` actually loads and executes the declared swaps. They are
**gated behind `UI_BROWSER_TESTS=1`** (an env var, not a cargo feature, so browser
flake never enters the `--all-features` required gate); the P1/P2 server-bytes
layers carry the cross-OS guarantee, so they run on one server OS, Linux, in the
engines of the devices the UI is run from. `UI_TEST_BROWSER` names the engine:
`firefox` (the default; headless Firefox through geckodriver 0.34 or later,
`FIREFOX_BINARY`, `GECKODRIVER_BINARY`), `webkit` (WebKitGTK through
`WebKitWebDriver`, `WEBKITWEBDRIVER_BINARY`, with `WEBKIT_BROWSER_BINARY` and
`WEBKIT_BROWSER_ARGS` naming the browser — MiniBrowser and `--automation` in CI)
or `safari` (Safari through Apple's `safaridriver`, `SAFARIDRIVER_BINARY`). Each
server is an external system tool, like `OMNISIM_PATH`, and runs on a port it
holds: geckodriver binds `--port 0` and announces it, `WebKitWebDriver` binds
`--port=0` and the harness reads the port from `/proc`, and `safaridriver` is
told a band port, which it exits on when it cannot have it. Teardown quits the
browser before the BFF and rp stop. WebKitGTK and Safari have no headless mode:
CI gives MiniBrowser a display with `xvfb-run`, on a screen whose centre, where
Xvfb's own pointer rests, is outside every scenario's window: a pointer over the
windows reaches the page as a stray `pointermove` in a simulated drag when
another scenario's window opens or closes. A developer runs it in their
own session or a headless compositor (`mutter --headless --wayland --no-x11
--virtual-monitor 1600x1000 --wayland-display <name>`, then `WAYLAND_DISPLAY=<name>`
for the run). Two tags hold an engine's limits, filtered in `tests/bdd.rs`:
`@touch` scenarios drive touch pointers, which only Firefox's WebDriver simulates
among these engines (WebKit's does on iOS alone), and `@browser-process-group`
reads the process group Safari, started through macOS, is not in. A Safari run
takes its `@browser` scenarios one at a time, since macOS runs one Safari and one
WebDriver session at a time. Run them under Bazel via the standalone
`--config=browser` (it sets `UI_BROWSER_TESTS=1` + `--spawn_strategy=local` and
forwards the harness's variables and the display's by name, like `OMNISIM_PATH`):

```
FIREFOX_BINARY=/path/to/firefox GECKODRIVER_BINARY=/path/to/geckodriver \
  bazel test --config=browser //services/ui-htmx:bdd
```

This Bazel path is for Linux: the browser layer runs on one server OS by design,
so macOS/Windows browser-under-Bazel is intentionally not pursued — the cross-OS
guarantee rides the P1/P2 server-bytes layers, which do run on every OS under
both build systems. The always-compiled `thirtyfour` dev-dep stays out of the
required gate: with `@browser` filtered out (env unset), the default BDD suite
is green on all three OSes under both Cargo and Bazel. (Under Bazel the run prints
a benign `cargo metadata failed … will use manifest directory as fallback` — the
insta golden-path resolver's expected fallback in the sandboxed build layout; all
snapshot steps still pass.)

An advisory **nightly** workflow ([`ui-browser-nightly.yml`]) runs this suite
against `main` on ubuntu in two engines, a matrix leg each — Gecko (non-snap
Firefox + geckodriver) and WebKit (Ubuntu's `webkitgtk-webdriver` and the
MiniBrowser `libwebkit2gtk-4.1-0` ships, under `xvfb-run`) — and an advisory
**weekly** one ([`ui-browser-safari-weekly.yml`]) in real Safari on a hosted
macOS runner, WebKit as Apple ships it, the release iPad Safari runs. Both
install OmniSim, as `test.yml` does, for the scenarios that drive an rp on
simulated devices (the flats page's training), and upload its logs when a
job fails. Each opens or
updates a tracking issue when its job fails or times out (a weekly job GitHub
cancels in its queue for want of a macOS runner files nothing: the
`tracking-issue` action reads whether the job had a runner). Neither is a required gate —
browser flake never reddens a PR; the per-PR P1/P2 layers carry correctness.

[`ui-browser-nightly.yml`]: ../../.github/workflows/ui-browser-nightly.yml
[`ui-browser-safari-weekly.yml`]: ../../.github/workflows/ui-browser-safari-weekly.yml

**Layout is measured in each engine** ([`layout.feature`]). DOM assertions see the
markup, not where an engine puts a box, and CSS leaves some layout to the engine:
the goals card's `#goal-rows`, a flex container and so its own formatting context,
sits beside the card's full-width floated legend at no width in WebKit unless
`legend + * { clear: both; }` clears it below. Seven scenarios read the elements'
boxes in the page (`getBoundingClientRect`), in a 1280 × 800 window unless a
scenario sizes it otherwise, and assert containment with a pixel of slack:
every goal chip, its button and an opened editor row's fields lie inside the
Acquisition goals card; **Frame…**, the goals card and **Delete** stay where
the review page's placeholder had them once the sky has landed, for a caption
of one line and of two, the survey stub keeping its cutout waiting while the
step reads their places; the framing view's bar spans the top of the window, its
drawing fills the rest below the bar, and the readout shows on the drawing; a
refusal in the framing bar's banner lies on a line of its own below the bar's
controls, as wide as they reach, with **Save as a new target** inside it and
clear of **Cancel** and **Apply**; each row of the targets list lays its
thumbnail, its target, its goals and its integration side by side inside the
row, none over another, each goal's bar at least 80 pixels long; in a window
1020 pixels wide, the narrowest the row lays its columns side by side in, with
goals whose words and camera settings run long, every goal's words lie inside
its row's goals and each bar is at least 60 pixels long; and in a window 950
pixels wide each row lays its goals across the row under its thumbnail and its
target, its integration beside the target. A failing step names the engine and
both boxes. With the `clear` rule taken out of `app.css`, the goal-chip step
fails in WebKit (the chip at no width at the card's right edge), and in Firefox
too at this window; with `.sky-words` keeping no room, the sky's step fails
in WebKit (**Frame…** some 45 pixels lower); with the banner sharing the
controls' line as a flex item of no basis, the banner step fails in both (a column some 235 pixels wide beside
the zoom); with a row of the targets list a block rather than a grid, the row
step fails (the target under the thumbnail), and with the goals' bar column 30
pixels wide, the bar step does; with the goals' column free to shrink below its
lines' width, the words step fails at 1020 pixels (the camera settings past the
column's edge), and with the narrow layout starting under 900 pixels, the
950-pixel step does.

[`layout.feature`]: ../../services/ui-htmx/tests/features/layout.feature

`browser.feature` carries four scenarios, all on the activity stream page,
`target_framing.feature` eleven more on the framing view,
`goals_editor.feature` one on the goals editor (below),
`suggest_exposures.feature` two on **Suggest exposures** (below), and
`targets_page.feature` one on the targets list, whose two rows' thumbnails,
asking in turn, each turn to their part of the survey image. Two
prove htmx executes — a smoke render (proves `htmx.min.js` loads) and an rp event
landing in the feed through the SSE extension's `sse-swap` (a safety monitor
flipped unsafe on rp; rp replays its history to a fresh subscriber, so the card
arrives whether the flip lands before or after the browser connects). Two are
robustness checks that harden teardown so BDD subprocess coverage is never
silently lost (the §5.4 hazard in
[`testing.md`](../skills/testing.md)):

- **Coverage invariant.** Quitting the browser *before* stopping the BFF lets the
  BFF shut down gracefully and run its `atexit` coverage flush; the scenario
  asserts the stop returns well under the 5s SIGKILL grace, plus a
  `COVERAGE_DIR`-gated non-empty `ui-htmx-*.profraw` check under a coverage run.
- **Worst-case orphan reaper.** The WebDriver server is spawned in **its own
  process group**, so a *simulated* crash (SIGKILL the server, orphaning its
  browser) can be cleaned up by a kill-the-tree reaper (`killpg` of the group);
  the scenario asserts zero survivors (a `/proc` scan scoped to that group, so it
  can never match a developer's own browser) and that a screenshot + page source
  landed at an absolute, chdir-safe path before the reap. It runs in Firefox and
  WebKit, whose browsers the server starts as its children
  (`@browser-process-group`).

> **Determinism note.** `thirtyfour` hard-requires `serde_json`'s `preserve_order`
> feature, which unifies across the workspace under `--all-features`, and changes a
> `serde_json::Value` map's iteration order. The stream page's payload dumps go
> through `canonical_json`, so the output is byte-identical regardless of the
> feature — keeping the P2 snapshots stable across Cargo (`--all-features`) and
> Bazel (where the binary has no dev-deps).

[`thirtyfour`]: https://docs.rs/thirtyfour/

**Test-only `/fixtures/*` routes (the `test-fixtures` feature).** A second
`@browser` feature ([`fixtures.feature`]) drives a `crate::fixtures` route set that
exists **only** when the `test-fixtures` cargo feature is on — it ships nothing in
the real binary, and the module is `#[coverage(off)]` so it never enters the
coverage numbers. These fixtures exercise htmx behaviors the server-bytes layers
(P1/P2) cannot observe: an `hx-swap-oob` swap updating a *second* region (plus the
negative — htmx silently drops an OOB element whose target is absent), an
`HX-Retarget` header moving a **byte-identical** body to a different target (the
body is a plain fragment; the divergence lives entirely in the response header — a
Layer A tripwire asserts the header, the browser asserts the landing), an
`HX-Push-Url` header changing the browser location, and a navigation answer
(`nav-up`, dispatched on the page's body) sending the browser on after the
element that asked has left the page, which the button does as htmx sends its
request (`htmx:beforeSend`). The BDD suite spawns a binary
built with the feature: cargo `--all-features` provides it; under Bazel the
`:ui-htmx_fixtures` binary (the drivers' `_mock` pattern) does, so
`bazel test --config=browser` stays green.

[`fixtures.feature`]: ../../services/ui-htmx/tests/features/fixtures.feature

**Test-only `/fixtures/sse*` routes (the `test-sse` feature).** A third `@browser`
feature ([`sse.feature`]) drives a `crate::sse_fixtures` route set gated on the
separate `test-sse` cargo feature (off by default, `#[coverage(off)]`, ships
nothing). A fixture page of its own wires the vendored htmx SSE extension
(`htmx-ext-sse@2.2.3`, vendored byte-for-byte from upstream; the htmx project is
Zero-Clause-BSD — htmx 2.0 split SSE out of core, so the embedded `htmx.min.js`
carries none; the fixture module embeds its own copy of the file the activity
stream serves) to **one** `sse-connect` EventSource
feeding **two** `sse-swap` regions, and an axum `Sse` endpoint pushes two named
events on a timer then holds the connection open. Two scenarios prove what only a
browser can: that both regions update from the single connection (async
server-pushed DOM updates, which have no server "bytes" for P1/P2 to assert), and
that an open SSE stream — which never closes on the shutdown signal (see the
[SSE proxy](#the-sse-proxy-streamevents)'s shutdown) —
still allows a graceful, coverage-flushing BFF shutdown **when the browser is quit
first**. The latter is the §5.4 coverage hazard with no in-process escape hatch (the
connection is held by the out-of-process browser), so `driver.quit()` must precede
`ServiceHandle::stop()`; the teardown order in `tests/bdd.rs` enforces it. The BDD
binary carries both `test-fixtures` and `test-sse` (cargo `--all-features`; Bazel
`:ui-htmx_fixtures`).

[`sse.feature`]: ../../services/ui-htmx/tests/features/sse.feature

**TLS/auth scenarios** (`auth.feature`, `tls.feature`) spawn the BFF with a
generated CA + service certificate (`rusty_photon_tls::test_cert`) and probe `/health` over
`rusty_photon_tls::client::build_reqwest_client`: with `server.auth` configured, valid
Basic credentials answer 200 while wrong or missing ones answer 401 with the
`WWW-Authenticate` challenge; without it, no credentials are needed; with
`server.tls` configured, the BFF answers over HTTPS.

**Setup page scenarios** (`setup_pages.feature`) spawn the BFF on a temp config
file, its `rp` block pointing at an address nothing answers on (the page reads no
rp), and drive the page through the shared `bdd_infra::setup_pages_steps!`: the
page shows rp's address; a changed address is saved and waits for the restart;
an address carrying credentials is refused with the file untouched; the address
of `pier-cam`'s page shows empty, is saved into a new `pier_cam` block that
waits for the restart, and one that is not an `http`/`https` URL or carries
credentials is refused above the form, naming `pier_cam.url`, with no block
written; a file whose `pier_cam` block is `null` starts, shows the address
empty, and saves one over the `null`; the survey camera's address shows
empty and its device number and timeout at their defaults, and is saved
into a new `survey_camera` block that waits for the restart, while an
address that is not an `http`/`https` URL or carries credentials, or a
timeout outside 1 s to 120 s, is refused above the form naming its key,
with no block written; `survey_camera.auth` is named as edited in the
file with its password off the page, and moving the survey camera
elsewhere asks first, then removes it; the `rp.auth`
block is named as edited in the file with its password off the page; moving rp
elsewhere or trusting another CA for it asks first, then removes `rp.auth` and the
saved page names it and the field that changed; behind the BFF's own login, rp's
password typed on that confirmation keeps `rp.auth` for the new address, and a
wrong one is refused with the file untouched; behind no login the confirmation
offers no password box; a save that leaves rp's address and CA keeps it; a file
carrying the retired `sentinel` block starts, and a save drops the block;
and a save posted from another site is refused.

**Activity stream scenarios** (`stream_page.feature`) cover the page's SSE and
fold-panel wiring, the front page answering with the stream, the navigation's
link to rp's setup page carrying the host the browser used, its link to
`pier-cam`'s page — at the host the browser used, its path ending in `/`, for
a configuration that names a loopback address, and absent for one that names
none, with nothing answering at that address — and the proxy:

- `stream_page.feature`: drives `/stream/events` directly over HTTP (SSE is
  server bytes — no browser needed for P1): a safety monitor flipping
  unsafe and back on rp produces `safety_changed` envelopes that arrive
  as rendered feed-card frames with `id:` = the envelope seq;
  reconnecting with `Last-Event-ID` replays only the missed tail; rp down → the
  "rp unreachable" status frame and stream end. The BDD client drops its SSE
  connection before stopping the BFF (testing.md §5.4). Browser-level SSE
  swap behaviour is proven by the `@browser` layer: `browser.feature`'s stream
  scenario and `sse.feature`.

### Targets-inbox BDD (`targets_page.feature`)

Same real-binaries rule, no OmniSim: scenarios spawn the real `ui-htmx`
and a real `rp` (`bdd_infra::rp_harness`), and seed the store through
**rp's own MCP tools** (`bdd_infra`'s `McpTestClient` calling
`add_target` — including the import form with a `source` block, so
provenance rows are the real thing, not fixtures). Target CRUD needs no
live devices; the filter roster, the cameras' readout modes and train PA
defaults are config-level, read back through `get_target_context`.
Coverage:

- A pending import renders in the inbox with its provenance line,
  default goals, and "inherit" position angle; an operator-created
  active target renders in the active roster.
- Each goal's line in the list shows its filter's colour, the frames
  taken against its count, or a time goal's good integration against the
  one asked, as a bar and in words, its binning and camera
  settings abbreviated, the whole summary as its title, and a goal with
  its frames marked met, over seeded frames; the row's integration
  reads taken against planned beside its ring.
- A pending target with no frames reads **New** and one with frames
  **Paused**, an active one whose every goal has its frames **Complete**
  with a full, green ring, and one short of that no status; a target
  that has taken nothing reads its plan with no ring; the head counts
  the targets and sums the active targets' integration.
- A row's thumbnail draws the imaging train's frame at the angle the
  train frames the target at, a mosaic's panels under its grid, each
  whole in a 3 : 2 view; on a train whose field rp does not know, the
  target's mark alone. Without a survey camera, no thumbnail asks for
  an image.
- With a survey camera, a row's thumbnail asks for itself once its row
  comes into view (`intersect once`), in turn with the others (`hx-sync
  "closest #targets-page:queue all"`), and the answer draws the frame
  over its part of the survey image, a PNG data URI; with a survey
  camera nothing answers at, the answer swaps nothing (`HX-Reswap:
  none`), so the row keeps its plain field. A colour survey's part is
  drawn in colour.
- A survey frame the list's thumbnail took serves the review page's sky
  without a second exposure: after the thumbnails of M 31 and then M 82,
  the review page of M 31 draws its survey image and the
  `sky-survey-camera` still points at M 82 (`GET /sky-survey/position`).
  With no frames kept, the sky points the camera at M 31 again and the
  step fails.
- The review form shows a blank PA field with the train-default hint
  for an inheriting target; saving `0` stores an explicit `0.0` and
  saving blank clears an explicit angle back to inherit (both verified
  through `get_target` over MCP — the blank-vs-0 contract end to end);
  a non-numeric PA re-renders with a field error and the input
  preserved; an out-of-range PA surfaces rp's own domain error.
- Editing goals replaces the goal set; a goal naming a filter outside
  the configured roster is flagged in the inbox — seeded by
  restarting rp over the same `data_directory`
  (`RpConfigBuilder::with_data_directory`) with a shrunk
  `filter_wheels[].filters` list, the only way a stale goal can arise
  since rp validates at write time.
- The goals editor row's readout-mode menu offers exactly the modes
  rp's configuration records for the imaging train's camera, after the
  blank entry; a stored goal whose mode the camera no longer lists —
  seeded by restarting rp with a shorter list — keeps it selected and is
  flagged on its chip, in its row and in the inbox.
- A goal's readout mode, gain and offset are stored (read back through
  `get_target`) and rendered back on its chip and in the inbox summary,
  on an rp whose `session.file_naming_pattern` carries their tokens; on
  an rp whose pattern lacks them, rp's refusal shows in the goals banner
  with the row preserved; a non-integer gain re-renders with a field
  error and writes nothing.
- Activate moves a pending target to the active roster; pause moves it
  back; discard removes it (verified in the store over MCP, not just
  the DOM).
- rp down → the unavailable card naming both causes, with a retry link.

The goals editor (`goals_editor.feature`) runs on an rp whose rig names
a filter roster, its camera's readout modes and largest binning, and a
file naming pattern carrying every camera setting's token, over a
pinned `data_directory` holding seeded frames (empty files named by the
pattern; rp's scan reads names, never pixels), with a second target in
the store so the menus offer the store's choices beyond the goal's own:

- Each goal rests as a chip reading its filter, count and exposure, its
  camera setting abbreviated and its progress from the seeded frames,
  and the review header sums the integration taken and planned.
- A chip opens into its editor row and closes back carrying the fields
  it opened with, its progress included; a goal whose exposure changed
  closes back without a bar, marked not saved.
- A count changed and closed with **Done** shows the frames taken
  against the new count, marked not saved, and the goals card says
  **Unsaved changes** with the number changed; its own **Save**, a
  submit button of the review form, writes the goals (read back through
  `get_target`), and the page drawn again carries no mark and no banner.
- An edit in an open row — a count typed, a binning chosen — puts
  **Unsaved changes** in the goals card before **Done**, through the
  row's own request; typed back to what `rp` holds, the banner goes.
- A goal added and closed is marked new, not saved; a goal removed
  leaves no chip and the goals card counts it, until a save writes the
  rest.
- The row's menus offer the roster's filters, rp's binnings, the store's
  exposures shortest first with **Other…**, and the store's camera
  settings under **Settings in use**, on its blank entry, each other
  menu on the goal's own choice; the row shows the goal's readout mode,
  gain and offset; **Other…** swaps in a typed duration, and a choice
  in **Settings in use** fills the three settings.
- A gain and offset typed into the row are stored, and a save of
  resting chips, an opened row and an added row writes the whole goal
  set (read back through `get_target`).
- A time goal rests as a chip reading the integration asked and the
  good integration, from seeded frames of several exposures; opened, its
  row shows its integration and offers the camera's `dark_exposures` for
  its fallback sub; an integration changed and saved is stored; and a
  save that edits only another goal of the target, or only the target's
  notes, writes the time goal back as it was.
- The **Goal** menu turns a fixed goal into a time goal of its count
  times its exposure, its frames still counting once it is saved, and a
  time goal back into frames of its fallback sub; a goal added as a time
  goal is stored.
- `rp`'s refusal of a time goal, an integration it cannot read or a
  fallback sub off the ladder, shows in the goals banner with the goal
  open.
- A goal binning the camera no longer takes — seeded by restarting rp
  with a smaller largest binning — stays chosen and is flagged on its
  chip, in its row and in the inbox.
- `@browser`: in a real browser, a count typed into an opened row puts
  **Unsaved changes** in the goals card before **Done** (the row's
  `input` trigger and its pause); closed with **Done** it marks the chip
  not saved with the frames against the new count, and the banner stays
  (the fragment's out-of-band answer); a choice in another goal's **Settings
  in use** draws its row again with the three settings filled and the
  goals card counting it; **Remove** of that goal swaps its row away and
  counts it there; the goals card's **Save** saves, and the page drawn
  again carries no mark and no banner. It proves what the server's
  bytes cannot: that htmx sends the whole goals card a control includes,
  fires **Settings in use** on its `change` with no `hx-trigger` of its
  own, and fills `#goals-unsaved` from the out-of-band answer, an empty
  main answer included.

Framing on the sky (`target_framing.feature`) adds a real
`sky-survey-camera` (`SKY_SURVEY_CAMERA_BINARY`) whose
`survey.endpoint` is `bdd-infra`'s in-process stub of SkyView and
hips2fits (`sky_survey_camera_harness::SkyViewStub`, as rp's suite runs
it; `start_refusing_wider_than` refuses, as hips2fits refuses a request,
a cutout wider than a field it is given), so no scenario reaches either,
and which `survey_camera.url` points at. The
rig's imaging train is rig2's `main` (530 mm, 9576 × 6384 px of
3.76 µm, mounted at 351.5°, no rotator), its camera's geometry written
into rp's configuration as rp records it:

- The review page's placeholder says "Drawing the sky… A target's first
  survey frame takes up to two minutes." beside its loading animation.
- The sky fragment, loaded by the review page's own `hx-get`, draws the
  imaging train's frame at the train's configured angle and field, its
  corners at the pixels the projection puts them for a seeded target,
  over a frame the camera took pointed at the target's centre (read
  back through `GET /sky-survey/position`), with its compass, its
  1° scale bar and its caption, which names the survey and its credit.
- With an instance configured for a colour survey, the image is a colour
  PNG.
- A train whose camera's geometry rp has not recorded draws the image
  with no frame and the caption saying so; with no `survey_camera`
  configured the plain field is drawn, without **Retry**; with nothing
  answering at the instance's address, the plain field with the reason
  and **Retry**, which asks again.
- The review page folds the name, angle and notes under a summary
  naming the angle the frame is at, and the position-angle hint names
  the angle a train with no rotator frames at.
- The framing view's page answers before its survey frame: a page of
  its own loading `framing.js`, its bar naming the target and the train,
  its **Apply** not pressable and no form, its placeholder saying "Taking
  the survey image… A target's first survey frame takes up to two
  minutes." beside its loading animation and loading the view from
  `/targets/m-31/frame/view`, and the sky-survey-camera still pointed
  where it starts (RA 83.8221°, Dec −5.3911°); the view, once loaded,
  points it at the target and draws the frame on its image. The steps
  that open the view follow the placeholder's own `hx-get` and swap the
  answer in for `#framing`, as htmx does.
- **Frame…** opens the framing view, a page of its own loading
  `framing.js`: its bar names the target and the train's field and
  angle, the survey image of a 1200 × 800 instance is shown through the
  `viewBox` three frame diagonals wide, the frame to move lies over the
  saved frame, the form holds no move, and the readout names the saved
  centre and the target's frames (seeded on disk under the slug, as
  the goals editor's scenarios seed them) keeping all of the field;
  **Cancel** is a link up to the review page (`data-up`).
- A drag written into the form's `dx` and `dy` and read out names the
  centre the inverse projection gives, the move folded into `east` and
  `north` with nothing left to fold, the share of the field the frames
  keep, and the frame the camera takes at the new centre, its corners at
  the pixels the projection puts them.
- **Apply** stores the centre the drag reached (read back through
  `get_target`), stamping `updated_by: "operator"` over a planetarium
  import's writer, and goes up to the review page (`nav-up`), which
  carries no banner; **Apply** folds in a drag no readout has answered; **Cancel**
  after a drag returns to the review page and writes nothing, the import
  still at its centre and its writer.
- With no `survey_camera` configured the framing view frames on the
  plain field, the whole of it, and says why; with nothing answering at
  the instance's address, it frames on the plain field with the reason
  and **Retry**, which asks for the view again in its place. A target rp
  does not hold is said so in the view's place, with **Retry** and no
  **Apply**.
- `@browser`: a drag of the frame in a real browser moves it, the
  readout follows and redraws the frame where the drag left it, and
  **Apply** saves the centre the readout named; the arrow keys nudge the
  frame 1′, and 5′ with Shift, the readout naming each move; **Retry**
  loads the view again, whose frame a press of an arrow key nudges 1′,
  the script having made the new drawing draggable once. Each step that
  waits for the view waits for htmx to settle it: htmx takes
  `htmx-added` off swapped-in content and fires `htmx:load` on it in one
  task, and `framing.js` makes the drawing draggable on that
  `htmx:load`, so a frame under a `#framing` without the class is one
  the script drags.
- The bar of a mosaic stored without an anchor panel names its grid as
  text, 2 × 1, beside **Overlap** on its 15 %, and offers no menu of
  grids. A change of overlap asks for the readout (the stage's `change
  from:` the element that holds **Overlap**), which shows the whole image
  with the panels to move; a press of the bottom **+**, written into `handles`
  as `framing.js` writes it, and its readout answer the bar's grid as
  2 × 2 (`hx-swap-oob`, the steps filling each element the answer names
  as htmx does), the panels numbered from the top left along each row
  and down the rows, and the mosaic's caption with its extent, planned
  integration and least overlap; **Apply** stores the `mosaic` block,
  still without an anchor panel (read back through `get_target`), the
  view opens again on the stored grid and overlap with its panels at the
  centres rp's `panels` report, and the review page's sky draws them
  there,
  numbered.
- A single frame offers a **+** on each side and no **−**, and its bar
  holds a blank `grid` and **Overlap** on 15 %. The right
  **+**'s readout answers the bar's grid as 2 × 1, `handles`
  empty, the zoom the single view the drawing still shows, and the frame
  to move as panel 1, where the saved frame lies, the centre the saved
  one; the drawing then offers a **+** on each side and a **−** on the
  right alone, and **Apply** stores a 2 × 1 mosaic at the saved centre,
  its cells numbered 1 and 2 round its anchor panel 1, which rp places at
  that centre. On a saved 2 × 1 mosaic without an anchor panel, the right
  **−**'s readout answers the bar's `grid` blank with the frame to move
  where the saved mosaic's panel 1 lies, and **Apply** stores no mosaic,
  at the centre rp placed panel 1 at.
- A target with 62 Light frames on disk, each with a `.json` and a
  `.wcs` beside it, grown by the right **+**: the readout says "62 frames
  taken · Apply moves them to panel 1 (m-31--p1)", and **Apply** leaves
  all 186 files under `m-31--p1`, named for it, and none under `m-31`, rp
  counting 62 Light frames of panel 1. The right **−** then says "Apply
  moves them back to m-31", and **Apply** leaves the single frame, the
  files under `m-31` again. On a mosaic stored round panel 3, frames
  under it, a **−** to that panel and a **+** before any **Apply** make a
  grid round panel 3 again at the overlap chosen, which **Apply** stores,
  rp still counting the panel's frames.
- A frame grown right, left and then down reads out its panels numbered
  3, 1, 2, 4, 5, 6 along each row, panel 1 over the saved frame, and keeps
  the numbers through a drag and a change of overlap; a **−** pressed and
  not yet read out goes with **Apply**, which stores the numbers of the
  panels kept, and the view opens on them again at the centres rp reports.
  **Apply** of a drag alone sends a mosaic stored with its cells numbered
  2, 1 back as it is, one of its panels with frames.
- A mosaic with no frames offers a **−** wherever its anchor panel allows;
  with a frame on one of its panels, none on that panel's side, and none
  at all on a 2 × 1 without an anchor panel.
- A framing round an anchor panel that rp refuses, a new panel's slug
  holding frames, saved as a new target has the numbers and the anchor
  panel of the drawing, and rp places its panels where the drawing showed
  them.
- Growing a frame into a mosaic whose new panel's slug holds frames
  (seeded on disk under `m-31--p2`, as the goals editor's scenarios seed
  a target's) is refused with rp's message in the banner, which offers **Save
  as a new target**; it
  creates `m-31-mosaic`, a mosaic with the original's goals, position
  angle, notes, `scheduling` and `grading` (seeded through rp's own
  `add_target`) and its active state, pauses the active original, which
  keeps its centre, and opens the new target's review page saying so;
  a second **Save as a new target** of the same pending original creates
  a second target (`m-31-mosaic-2`) rather than editing the first, both
  pending, the original still pending.
- The view's bar offers **−**, **+** and **Fit** beside an empty `zoom`,
  and the drawing carries the single frame's view as `data-fit`, an eighth
  of its width as `data-min-width` and the widest view, four times the
  image round its centre, as `data-widest`. A zoom written into `zoom`,
  as the script writes it, is the view the readout of a drag draws, its
  compass and scale bar in the zoom's corners, the drawing still
  carrying the single frame's view; a **+** that makes the frame a mosaic
  keeps the zoom, the drawing then carrying the whole image as `data-fit`.
- Over a survey image from an instance on hips2fits (the stub's colour
  survey), a zoom written wider than the image is the view the readout
  draws, and that readout answers `#framing-wider` asking for the wider
  survey image, whose answer defines `#framing-wider-image` four times
  the image's size round its centre and asks for the readout again once
  it is swapped in (`HX-Trigger-After-Swap`), the `sky-survey-camera`
  then reporting four times its optics' field (`GET
  /sky-survey/optics`); a readout after it asks for none. A single frame
  grown to 5 × 1 carries a `data-fit` wider than the image that holds
  its handles, its readout asks for the wider image, and once the wider
  image arrives the readout it asks for drops the line that the mosaic
  reaches beyond the survey image. With no survey camera, or with an
  instance on SkyView, the view starts `wider` at `none`, and no readout
  asks for a wider image. A wide cutout the survey stub refuses answers
  the slot with `wider` at `failed`, the reason and **Retry**, and the
  readout's line names the survey image.
- `@browser`: **+** halves the drawing's view round its centre and
  writes it into `zoom`, the readout it fires drawing the compass in the
  zoom's corner, and a nudge's readout keeps the zoom; **Fit** returns
  to the frame's own view and empties `zoom`. Zoomed in, a drag moves the
  frame by its length on the screen over the drawing's scale at that
  zoom: the move the readout folds into `east` is the drag in the
  image's pixels. The drag begins while the second **+**'s readout may
  still be answering, and a readout sent mid-drag folds only the part
  dragged by then, so the step reads `east` once the readouts have
  folded the whole drag: `dx` and `dy` at zero and no readout in
  flight. Two fingers on the drawing — `WebDriver`'s touch
  pointers, two at once — move nothing: a first finger's drag that a
  second finger's touch interrupts puts the frame back, the readout
  still naming the saved centre, and the fingers spreading zoom the view
  in round their midpoint.
- `@browser`: the bar of a single frame shows no grid and no **Overlap**,
  and offers **−**, **+**, **Fit**, **Cancel** and **Apply** alone; a
  **+** shows both, 2 × 1 at 15 %, a **−** hides them again, and an
  overlap chosen between the two is the one the next **+** grows the frame
  at. **Apply** then stores that mosaic of a target with 62 frames, which
  rp counts under its anchor panel.
- `@browser`: a mouse's click of the right **+** on a single frame,
  moving 3 pixels while its button is down, presses it and drags
  nothing: panel 1 is drawn where the frame was on the screen, the bar
  naming 2 × 1. A tap of the right **−**, a touch
  pointer's, leaves the single frame where it was. Zoomed in,
  each handle is a twelfth of the drawing's height across on the screen,
  a tap of the top **+** makes a 1 × 2 mosaic, and Enter on the bottom
  **+** a 1 × 3, the focus on that handle in the new drawing, whose panels
  are numbered 2, 1, 3; **Apply** stores them so, round panel 1.
- `@browser`: while **Apply**'s request waits (the page's `POST`s held
  back in the browser until the step lets them go), the bar says "Waiting
  for the frame in progress…" and **Apply** cannot be pressed, a nudge's
  readout answered meanwhile leaving both so; let go, the one request
  stores the framing and goes up to the review page.
- `@browser`: over a survey image from an instance on hips2fits, the
  bar's **−** pressed three times zooms the drawing out past the image to
  its `data-widest`, and a fourth no further, `zoom` holding the widest
  view; the readout the zoom fires asks for the wider survey image, which
  the drawing then draws by reference above the plain field and under the
  survey image, four times the image's size round its centre.
- The two scenarios that drive touch pointers, the two fingers and the
  handles' taps, are `@touch`: they run in Firefox alone, since WebKit's
  WebDriver simulates touch on iOS only (§ BDD Tests above).

Assertions are DOM-based (`scraper`), like every other suite. Snapshot
goldens cover the byte-stable empty-state page only — target rows carry
run-varying store timestamps, so the dynamic pages rely on the DOM layer
(the same reasoning that keeps the rp-unreachable card out of the
snapshot set). The unavailable-card presentation is a unit-level
concern (a stubbed client error), not a BDD scenario — driving rp's real
safety gate needs an OmniSim SafetyMonitor this suite deliberately
avoids.

### Suggest exposures BDD (`suggest_exposures.feature`)

The scenarios spawn the real `exposure-model` (`EXPOSURE_MODEL_BINARY`)
registered in rp as a `tool_provider`, over a store seeded before it
starts, through the provider's own library: one measured camera mode and
a sky fit whose typical dark levels cover some of the wheel's filters and
not others. The rig is the goals editor's: a filter roster, the camera's
`dark_exposures` and a file naming pattern with every camera setting's
token. Nothing is stubbed between the page and the store, so a change of
the provider's answer the page cannot read fails here.

- The view's bar offers **Suggest exposures**, and its panel opens on the
  wheel's filters with the default parts; **Close** takes it away; an rp
  without the provider draws no button.
- A suggestion names each filter's share, its time goal with its camera
  settings and fallback sub, the swamp factor and the read noise's
  share, the overhead and the reasons, and marks a typical dark level an
  estimate; a filter with no sky shows its share and that its mode and sub
  are the operator's; until **Apply these goals** the stored goals are
  what they were.
- Applying writes the suggested goals, read back through `get_target`:
  the goal in a suggested filter goes, a fixed goal in a filter the
  suggestion does not name stays, with its frames counted; and the review
  page's goals editor opens the new goals like any other.
- A goal kept beside a suggestion that could count its frames, and a
  naming pattern that lacks a setting's token, show rp's refusal, the
  suggestion still there and the stored goals untouched; goals saved
  elsewhere between the suggestion and its application are not
  overwritten.
- A camera with no measured mode, and a ratio with no parts, say what is
  missing and offer nothing to apply.
- A mosaic is suggested for as a whole, by its own slug, each goal's
  integration one panel's.
- A frame moved, or grown by a handle whose press is not read out yet, is
  told that the suggestion is for the saved framing; applied, the grown
  one is suggested for as a mosaic.
- `@browser`: in a real browser the button opens the panel over the
  view, inside the window, and over the framing's **Apply** in windows
  1280, 1024 and 820 pixels wide; a total typed and **Suggest** pressed draws the
  cards; ticking a goal's **Keep** turns its line from "goes" to "stays" and
  unticking it back;
  **Apply these goals** says they are saved, the framing view still there
  under the panel; and the link up opens the review page with them as chips.
- `@browser`: with the BFF stopped under the open page, **Suggest** and
  **Apply these goals** each say that the connection ended, and **Suggest**
  can be pressed again.

### Tonight BDD (`targets_tonight.feature`)

The same real binaries: the real `ui-htmx` and a real `rp` at a site at
latitude 47.6° north, where a target at Dec +88° or +89° stands above its
floor all night and one at Dec −80° never rises, so what each row draws
holds on whatever date the suite runs. The windows, the Moon and the goals'
holds are checked against `rp`'s own `get_night`, not against a copy of the
planner's rules. Coverage:

- A row draws each window `rp`'s night gives its target as `<time>`
  elements in UTC, reads the Moon as the night gives it, and marks each
  goal the night says the Moon holds; a target that never rises reads "Not
  up tonight"; the head names the zone.
- A rig without a site: the list draws without the night and says so.
- Tonight's order (two always-up targets in name order, then the one never
  up, then the complete one) and the name sort, with the list's address.
- The chips **Up tonight**, **Complete** and **To review**, which leaves
  the active section out, and the search, case aside.
- **Activate** pressed with the controls at a chip and a search answers the
  list as they chose it.
- The Imaging now stream, over a camera on the Alpaca simulator: a light
  frame's start shows its target's pill, a flat changes nothing, another
  target's light frame moves it, and the stream sends no `id`; a reader
  that connects after the frame started rebuilds the pill from rp's history.
- `@browser`: the pill shows on the row being imaged alone, and stays
  through a chip's redraw, the address following the chip; and every time
  in the list, and its zone, are the browser's. The suite's Firefox and
  WebKit run in a zone half an hour off UTC without daylight saving
  (`TZ=Asia/Kolkata`), so a time left in UTC reads wrong whatever the date;
  Safari keeps the Mac's zone, and checks the zone's name alone.

The pill's deadline, a frame replayed after its pill would have gone, a
failed frame and a mosaic's panel are unit-level (`sse_proxy.rs`), on
scripted envelopes and times; the night's markup, the Moon's wording and
tonight's order are too (`pages/targets/tonight.rs`, `pages/targets.rs`).

### Flat-training BDD (`flats_page.feature`)

Same real-binaries rule: scenarios spawn the real
`ui-htmx`, a real `rp` and a real `calibrator-flats` registered in rp's
`plugins` with its tools ungated, the provider's store seeded before
it starts (`calibrator_flats::store::FlatStore`, since redb admits one
process at a time). rp's train names a camera, a filter wheel and a
cover calibrator at an address nothing answers on, so
`get_flat_training` reads the camera as unreadable and every record's
status `unknown`, deterministically. Coverage:

- A train's seeded records render grouped by binning and settings, each
  group's heading naming them and its rows the filters in order, with
  the camera line saying the camera could not be read; a train without
  a cover calibrator is not listed.
- **Delete all** of a group removes every record at its settings,
  `null` settings included, and leaves another group; **Delete** of a
  row removes that filter's record alone, a filterless record's beside
  a filter's at the same settings included; each answers the refreshed
  page with the banner naming what went, and `get_flat_training` over
  MCP agrees.
- A delete whose record is already gone shows the provider's refusal
  in the banner.
- A train with no records says it has no flat training yet; an rp with
  no train that has a cover calibrator shows the empty card.
- An rp with no `calibrator-flats` registered renders the unavailable
  card, naming the missing provider as a cause.
- **Retrain** of a group fills its train's form with the group's
  settings and filters; a goal pick, for a target whose goals name a
  setting, fills it with that setting and the goals' filters and says
  how many of them are untrained.
- A post from another site — no `Sec-Fetch-Site` or `Origin` naming the
  page — is refused `403` and starts nothing.
- A training while another workflow's lease holds the train fails in
  its card naming that lease, and nothing moves.

The training scenarios add OmniSim (`bdd_infra::rp_harness::OmniSimHandle`,
every device class reset before each scenario as `calibrator-flats`' own
suite does, the OmniSim scenario `@serial` so no other scenario's reset
lands while it trains, and the Bazel target tagged `resources:omnisim:1`):
rp's train is then the simulator's camera, filter wheel and
cover calibrator and `train_flats` runs for real, with `calibrator-flats`'
`tolerance` at 1.0 so a filter converges at its first probe. A training
of Luminance at the simulator camera's settings (readout mode `Default`,
no gain, no offset) answers its card at once, the card polls until the
training finishes and names Luminance trained, and the page then lists
the record. The rig has no power map, so the power steps are a
unit-level concern.

Its snapshot golden is the grouped page: the seeded records carry fixed
times and rp's message for the unreadable camera is its own, so the page
is byte-stable. A stale record's verdict, which needs a camera rp can
read, and an rp nothing answers at are unit-level concerns, with a
stubbed client.

### Navigation BDD (`navigation.feature`)

The targets and framing scenarios' rp, store and BFF, plus a real
browser for what only a browser's history shows:

- A page answers `Cache-Control: no-store` and loads `/assets/nav.js`,
  and so does the framing view's page (`target_framing.feature`).
- The inbox's **Activate**, **Pause** and **Discard** and the
  flat-training page's **Delete** (`flats_page.feature`) answer without
  pushing an address.
- **Pause** and **Activate** on the review page draw its buttons again,
  the button flipped, pushing no address; **Delete** there answers
  `nav-up` to `/targets` with nothing to swap.
- The error card of a target rp does not hold links up to `/targets`.
- `@browser`: from the inbox through **Review** and **Frame…**, the
  framing view's **Cancel**, and its **Apply**, go back to the review
  page, and Back from there reaches the inbox; **Delete** on the review
  page goes back to the inbox, which no longer lists the target, and
  Back from there reaches the page before the inbox; a review page
  opened in a tab of its own (a click on a `target="_blank"`
  `rel="noopener"` link to it), with an entry after it that Back left,
  goes up from **Delete** to the inbox in place of itself; **Save as a
  new target** opens the new target's page, which says so, and
  **Frame…** then **Apply** there goes back to it saying nothing;
  **Pause** on the review page keeps the notes typed into its form, and
  Back to the inbox after it shows the target pending. A step
  that waits for an address waits for its page to have loaded and to
  carry no `data-nav-stale`, so a Back never lands while a page restored
  from the back/forward cache loads again. A step that presses something
  below the review page's sky waits for the sky to have taken its
  placeholder's place, since a sky whose words outgrow the room the
  placeholder keeps for them moves what is below it as it lands.

### Unit Tests

- `config.rs`: defaults, the required `rp` target (missing/null rejected),
  the retired `drivers` key's rejection, the retired `sentinel` block ignored
  and never written back or shown on the page, and JSON load; the optional
  `pier_cam` block — absent by default and never written while unset, a
  `null` block or address read as naming no page, the page's path ending in
  `/`, the address trimmed and written back as written,
  a non-`http`/`https` address or one carrying credentials refused naming
  `pier_cam.url` without echoing it, an unknown key refused, and the setup
  page drawing `pier_cam.url` as a text input it can clear; the optional
  `survey_camera` block — absent by default and never written while at its
  defaults, a `null` block read as naming no instance, a block naming its
  address alone taking the defaults, a full block written back as written,
  each key's refusal naming it (an address that is not an `http`/`https`
  URL or carries credentials, without echoing them; a device number that
  is not a whole number; a timeout that is not a duration or lies outside
  1 s to 120 s), an unknown key refused, the password off `Debug`, and the
  setup page drawing its address, device number and timeout as inputs and
  its `auth` as edited in the file.
- `setup.rs`: the `UiHtmxDriver` rules — rp's address must be an `http`/`https`
  URL without credentials, it is trimmed, `--port` pins `server.port`, and
  the survey camera's password is a secret the page never carries.
- `lib.rs`: `AppState::from_config` (rejects URL-embedded credentials, trims
  rp's address, links the `pier-cam` page the configuration names and none
  when it names none, takes the survey image with the camera the
  configuration names and with none when it names none, and refuses a
  survey camera CA that does not read); the links to rp's setup page and to `pier-cam`'s page
  following the browser's host for a loopback address and written as is
  otherwise; a rendered page's navigation with and without the **Pier cam**
  link; `/` answering `303` to `/stream`; `/setup` served once the pages are
  attached.
- `io.rs`: `ReqwestHttpClient` connection-refused error path (mirrors sentinel).
- `rp_client.rs`: `GET /api/equipment` parsing (every kind, the singular
  mount) and the non-2xx → transport error mapping — mocked `HttpClient`.
- `pages/mod.rs`: the shell's navigation (both tabs, rp's setup link, the UI
  settings link, the **Pier cam** link only when the links carry it; none on
  the bare shell).
- `pages/stream.rs`: table-driven `EventEnvelope → Html` renderers — one case
  per event family from the rp catalog (started/terminal/failed payload
  fields, severity classes, elapsed formatting, unknown-event fallback,
  `stream_gap` divider).
- `sse_proxy.rs`: the incremental SSE frame parser (frames split across
  chunks, CRLF, multi-line `data:`, comment lines, missing `id:`), and the
  proxy against an in-test axum stub serving a canned rp stream (streaming is
  beyond mockall): cursor forwarding, frame `id`
  placement, gap + disconnect translation.
- `assets.rs`: each embedded asset served with its content type,
  `framing.js` among them.
- `pages/targets.rs`: the PA tri-state (blank → explicit `null`,
  number passthrough, non-numeric → field error), the
  `get_target_context` join (the filter roster, the readout modes and
  the binnings in rp's order, and the imaging trains with their
  defaults, rotators and fields) and the inherit hint, the rotator line
  for each train with no rotator, the disclosure's summary (a train with
  no rotator, one with a rotator, a camera whose angle is not
  configured, no imaging train), the review page's order (the sky's
  placeholder and **Frame…** under it, the goals, the disclosure), no
  banner for a `framing` it does not know, the new target's
  banner `?framing=new` asks for, naming the original `paused` names, and
  the disclosure opening on
  a field error, a row's progress read in goal order, the inbox's
  binning flag, a mosaic's inbox row naming its grid and counting each
  goal's frames on every panel and a single target's naming none, inbox
  ordering (pending by `updated_at` desc, active by
  name), and — through a stub `TargetsClient` — the review page's
  progress bars and integration header, a mosaic's planning each goal on
  every panel against rp's summed progress, the goals card carrying what
  rp holds and no unsaved changes, the save path (a bad count or gain
  opening its goal, rp's refusal of one goal opening that goal and
  keeping the others as chips, a rejected save's goals card counting the
  changes against what rp still holds) and the states the end-to-end suite
  can't produce: the unavailable card naming the safety gate, a failed
  context or store read, and the `Malformed` error banner.
- `pages/targets/goals.rs`: a time goal's round trip through rp's wire,
  its chip, its row and `held`, its chip's words, summary and bar, a
  mosaic's panels capped at the integration, and its share of the header;
  the **Goal** menu carrying what a goal asks from form to form; the
  fallback sub's menu; grouping by key a form of resting chips, an
  open row and a row filled from **Settings in use** into the right
  goals in the order the keys appear, trimming, names outside the goal
  shape (a key of other than letters and digits among them) ignored;
  **Settings in use**'s choice standing for the three settings and its
  blank entry leaving the typed ones, and **Other…** opening a blank
  typed duration; the quick fill's option values round-tripping a mode
  that holds `|`, its labels, the chip's abbreviation, and its options
  (its blank entry chosen, the camera's own settings, the store's
  combinations); the row's readout-mode, gain and offset fields (a
  stored goal opening on its values, a blank one blank) and a choice of
  **Settings in use** filling them; the exposure menu's order, a stored
  duration the store does not use among its options and one rp cannot
  read offered last; a stale binning kept as a chosen, badged option and
  the binning flag's rule; a filter outside the roster kept and badged;
  a blank row submitting as blank and added rows' keys apart; a chip
  opened and closed again keeping its fields; the bar (rp's `good`
  against the count on the page, a mosaic's times its panels, none for
  a changed form, filter, binning, exposure or camera setting, nor for a count
  that is not a positive whole number); the chip's **not saved** and
  **new, not saved** marks and none for a goal as rp holds it; the
  `held` field round-tripping what rp holds, and one missing or
  unreadable holding nothing; **Unsaved changes** for an edit, an
  addition and a removal, naming each count, and none when the page's
  goals are rp's or a blank row is all that was added; the goals `set_goals` takes (string
  passthrough, a blank camera setting left out, a bad count naming its
  goal, a non-integer gain or offset as its goal's field error); the
  goal rp's refusal names; reading goals from rp's wire and the inbox
  summary, a mosaic's counting the goal's frames on every panel; the
  stale-goal flags (an empty list flags nothing); the readout-mode
  field; the integration header and the integration planned, a mosaic's
  on every panel; and the `goal-row` and `goal-chip` fragments, through
  a stub `TargetsClient`, the goal `key` names drawn with the banner
  out of band, **Remove** answering the banner alone, **Add goal** a
  blank row alone, and their reads failing to text inputs.
- `pages/targets/sky.rs`, through stub `TargetsClient` and
  `SurveyCamera` seams: the angle rule (a train with no rotator at its
  camera's angle whatever the target's, with no default not configured,
  a train with a rotator at the target's effective angle); the frame on
  the survey image at the projection's corners with its caption, compass
  and scale bar and no **Retry**; a rotator's train drawing the target's
  angle; an unconfigured angle drawn north-up and dashed with its
  caption; a train without `focal_length_mm` and one whose camera has
  not connected drawing no frame, each with its caption; no imaging
  train drawing the image alone; no survey camera drawing the plain
  field without **Retry**; each failure (unreachable, refused pointing,
  failed exposure, timeout) drawing the plain field with its caption and
  **Retry**, and a camera the server does not list without it; an
  unreadable target with **Retry**; the placeholder's `hx-get` on load,
  with its loading animation and its words;
  the scale bar shortening on a narrow image; a mosaic's panels drawn
  where `Mosaic::panels` places them, each carrying its number and
  centre and numbered at it, with the mosaic's grid and overlap in the
  caption; a mosaic drawn with its own train's frame, not the first
  imaging train's; a mosaic whose train the rig does not image with
  drawing no panels and saying so; and a layout reaching beyond the
  image when a corner lies off it.
- `pages/targets/framing.rs`, through stub `TargetsClient` and
  `SurveyCamera` seams: the fold of `dx` and `dy` into `east` and
  `north` (a drag right is a move west, a drag down a move south, a drag
  on top of a move made, a move with no drag unchanged, the folded centre
  the pixel the drag reached); **Apply**'s centre (the saved centre
  exactly as rp gave it with no move, a move east through the
  deprojection, a drag not yet folded in stored as the readout would fold
  it) and right ascension kept in `[0, 24)`; the form round-tripping the
  view and the move, a view without a frame or an angle, a form without a
  move, and a field missing or garbled named; the bar's text for each
  train; the move's words; the frames line (none, one, the share kept,
  no frame, frames that cannot be read, and those **Apply** moves to the
  anchor panel and back, one or many, but not the ones rp would refuse to
  move); the page answering without a
  survey frame (a survey camera that fails the test if asked), a page
  of its own whose bar names the target and the train, or no train while
  rp's configuration does not read, with **Apply** not pressable, no
  form, and the placeholder loading the view with its loading animation
  and its words; the view, in the placeholder's place and loading
  nothing more, with its form, its image defined once and drawn by
  reference through the single view's `viewBox`, the saved frame under
  the frame to move, the readout, and a bar whose `grid` is blank and
  whose **Overlap** is on 15 %, no choice in it making a mosaic; the plain
  field without and with **Retry**, which asks for the view again in its
  place; the cross for a train whose field is unknown; the dashed north-up frame of an unconfigured angle;
  an unreadable target said so with **Retry** and no **Apply**, on the
  page and in the view's place; the readout folding a drag and
  redrawing the frame, answering the move when the frames cannot be
  read, and refusing a form it cannot read; and **Apply** without the
  script saving the saved centre, sending the centre a drag reached and
  nothing else, a refusal answered in the banner with no redirect, an
  unreachable rp, and a form it cannot read writing nothing. Of a
  mosaic: the form carrying a saved mosaic back, its panels' numbers and
  its anchor panel with it, and the bar's grid the same, readout after
  readout, a grid without them, or with ones that do not fit it, refused
  naming the field; a blank grid asking for a single frame and a grid for
  its mosaic at **Overlap**, whichever the target is saved as, and a form
  with a frame but no `grid` refused; without a frame, the framing as
  saved and neither field in the bar; a grid or overlap garbled or out of rp's ranges refused naming
  its field; a mosaic opening on its own grid and overlap, offered
  whatever they are; rp's panels at 351.5° drawn at their
  corners' pixels, numbered from the top left along each row and down
  the rows, through the whole image, the saved mosaic's dashed under
  them; the caption's extent, integration and least overlap, its warning
  below half the overlap asked for and at a gap, and at Dec +70° the
  panels turning apart; a mosaic wider than the image saying so; the
  frames line's least share a moved mosaic's panels keep, and the frames
  alone for another grid or a framing made single or mosaic; **Apply**
  sending a mosaic's block, every cell's number and the anchor
  panel in it, a grid left as it was among them, `null` for a mosaic made
  a single frame, and
  no `mosaic` for a single frame or a view without a frame; rp's
  refusals naming a new target offering **Save as a new target** and
  others not; the new target's name and its slug free of the store, and
  the fields it carries; and **Save as a new target** pausing an active
  original after the add, pausing nothing for a pending one, saying so
  when the pause fails, reporting an add that edited a target in place
  or that rp refused, adding nothing for an unreadable original, and
  the readout of a mosaic redrawing the panels at the new centre with
  the caption. The zoom: the bar's **−**, **+** and **Fit** beside an
  empty `zoom`, and the drawing carrying the framing's own view, the narrowest
  zoom of its own part and the widest view; the readout drawing through
  the zoom the form carries, the compass and the scale bar in its
  corners, the drawing through the framing's own view when `zoom` is
  blank, a zoom within a single frame's view drawn as it is in a mosaic's,
  one wider than
  the image drawn as wide, one beyond the widest view moved inside it,
  and a `zoom` it cannot read refused naming it; and a mosaic's panel
  numbers at most a twelfth of the height a zoom shows. The widest view
  four times the image round its centre; a framing's view widened to hold
  it with its handles' margin, a single frame's when only its
  handles pass its own part, and never past the widest view; the
  plain field drawn over the widest view under the wider image's
  reference and the survey image's; the wider image placed by a scale
  round the image's centre, refused when its extent is not four times
  the image's, failed with the reason and **Retry** where asking again
  helps, rendered at the survey image's `levels` (the same survey value
  the same grey in both), and a `levels` it cannot read refused; `wider`
  read back, and a value that is none of blank, `none`, `asked`, `held`
  and `failed` refused naming it; the view starting `wider` at `none`
  over the plain field and over a survey whose backend is not hips2fits
  or is unread, and asking at once when it opens on a framing that
  reaches past the survey image; and the readout asking for the wider
  image only while `wider` is blank, and only once the view or the
  framing with its handles reaches past the survey image, its line on a
  mosaic beyond the image naming the survey image until the wider image
  is held and the wider image once it is.
  The handles: the bar's grid as text with no menu of grids; the
  presses read from `handles` in order, and a word that is none refused
  naming it; round an anchor panel, no press moving the centre or any
  panel kept, and the framing's every panel and handle within the view
  **Fit** returns to, whichever panel is the anchor; without one, each
  **+** growing its side's axis and moving the centre half a step toward
  it, the panels already placed keeping their centres (for a 2 × 1 grown
  to 3 × 1 at the equator within the 10″ rp's fixed step on the moving tangent plane leaves, at 351.5°
  and at 0°; at +41° the kept block's centre fixed and its panels turned
  by the turn of north), and a **−** likewise, a **+** and a **−** on one
  side undoing each other; a **+** on a single frame making it the anchor
  panel of a 2 × 1 or 1 × 2 at **Overlap**'s value, numbered 1, or as the
  anchor panel of the saved mosaic a **−** left it of, a new panel's number
  above every one the grid holds, and a **−** that leaves one panel making
  it a single frame at that panel's centre; no **+** at 8 on its
  axis and no **−** of a single frame, a press there changing nothing; no
  **−** on a side with a panel that has frames or the anchor panel, nor
  one leaving a panel with frames that is not the anchor panel rp stores,
  nor, while the frames cannot be read, one that takes a saved panel, the
  fold taking none of them either;
  the handles offered on a single frame, a 2 × 1, a 1 × 8 and an 8 × 1,
  each just outside the middle of its side and a twelfth of the height
  the drawing shows across, at any zoom, focusable and named; the
  readout of a press answering the bar's grid out of band, blank for a
  single frame, and the zoom only when the press makes or unmakes a
  mosaic, keeping the view shown, never **Overlap**,
  and a readout without a press answering none of them; and **Apply**
  folding a press not yet read out, a **−** by the frames rp counts as it
  is folded, and writing nothing when they cannot be read.
- `targets_client.rs`: the MCP URL and credential mapping, the three-way error
  split, `get_target`'s progress, a mosaic's `panels` (or their `null`)
  and a single frame's `light_frames` flattened beside the target's fields, and the unwired test
  default.
- `pages/flats/training.rs`: a readable camera's own readout modes, the
  form starting at the one it is in, and an unreadable one's form
  offering the rig's, starting at a mode the train's records name.
- `flats_client.rs`: the MCP URL and credential mapping, the train ids
  read in `get_target_context`'s order and a context without them
  malformed, the three-way error split, an rp nothing answers at
  unavailable, and the unwired test default.
- `flats_training.rs`, through a stub `FlatsClient`: the lease taken
  before anything else and released before the power-down; the outputs
  that carry the train's devices and read off powered up, and those
  `power_up` answered `switched` powered down after `train_flats`
  answered, a refusal included, every asked-for output after a
  `power_up` refused as a whole; the outputs left on, and the lease to
  its idle window, after a cancelled `train_flats` or a lost connection; a cancel before the power-up
  powering nothing, and one during it training nothing; a refused
  power-down reported; nothing powered on a rig whose outputs are on or
  that has no power map; a refused lease ending the training with rp's
  refusal and nothing asked after it; progress messages reaching the
  card; one training at a time.
- `pages/flats.rs`, through a stub `FlatsClient`: a group's label naming
  every setting and a `null` one as absent, the delete URL leaving out a
  `null` setting and percent-encoding the rest, the groups' order, the
  trained time to the minute in UTC, the delete query naming every
  setting with `null` for one left out and an empty filter as the
  filterless record, `null`, a train without a cover
  calibrator unlisted, a stale record's changed fields and the camera
  line of a camera rp reads, a train's refused training in its own
  section, the unavailable and malformed cards, and a delete answering
  the refreshed page with the filters that went.
- `pages/targets/exposures.rs`: the default parts on a wheel with
  broadband filters, with narrowband alone and with neither; the form's
  parts read, blank and zero left out, a fraction refused; each line of a
  card from the provider's answer, measured, typical, from the catalogue,
  clipping, unknown, and the marks of estimates; what each of the
  target's goals is told of its frames; the merged goal list, its order
  and the kept goals field for field; the goals changed since; the hint
  each kind of missing measurement carries; no button without the tool,
  or when rp's catalog cannot be read.
- `exposures_client.rs`: the tool looked for in the catalog, the call's
  arguments, and each `McpCallError` mapped.
- `sky.rs`: the gnomonic projection (the centre at the plane's origin, a
  point due north at the tangent of its distance, a greater right
  ascension to the east, the far hemisphere refused) and the
  deprojection of a tangent-plane offset round-tripping it to well
  under a pixel, a frame's corners at 0° and 90° and the same rectangle
  half a turn round, at 351.5° on the image the frame's long side running
  from lower right to upper left (north up, east left: 351.5° raises the
  frame's east end), the image's centre at the tangent point with north
  up and east left, a degree's length, and the plain field's scale;
  the image projection's inverse (a pixel to the sky and a point to the
  image and back, each to well under a pixel; left of the centre east,
  above it north); the single view's `viewBox` three frame diagonals
  wide round the centre, the whole image when narrower or with no frame;
  and the share of a field two frames keep: all of it unmoved, three
  quarters for a quarter of the frame along it, half for half the frame
  across it, the product of the two for both, none beyond its width,
  and less than a slide along its axis for a move in right ascension away
  from the equator, which turns the frame; a mosaic's `viewBox`,
  the whole image; the image holding its own pixels, its edges included;
  a mosaic's panels `rp`'s, numbered from the top left, and none for a
  grid or centre `rp` would refuse; a coord's point of the sky; a
  mosaic's extent, its frames less the overlaps; and a zoom within a
  view: the view asked for within it, none wider than it nor narrower
  than the narrowest asked, at its proportions, centred where asked and
  moved back inside it where it would reach beyond; the widest view, four
  times the image round its centre; the smallest view at the image's
  proportions holding a part of the image and a rectangle with a margin a
  share of its own height; the half step from a centre
  toward each side, the panel rp's 2 × 1 or 1 × 2 grid round it places
  on that side, a frame's width or height less the overlap apart; and
  the half step taken back, from which the half step lands on the point
  it was taken back from, at the equator, at +41° and at +70°, at 351.5°
  and at 0°; and the angle a grid is numbered at, within a half-turn of
  north, its frame's corners rp's panel's corners in order.
- `survey_camera.rs`, through a stub of the instance: one frame at a
  time, the pointing and then the field (`null` for the optics' own, the
  width for a wider one) sent before the exposure, the connect when the
  camera is not connected, an exposure still in flight waited for
  before the pointing, and each failure (refused pointing, refused
  field, refused exposure, failed exposure, timeout, a frame not the
  optics' size, one of two planes) mapped to its caption and whether
  **Retry** helps; a colour frame read whole; a frame whose survey cannot
  be read, kept; the survey's backend read with its name; the frames
  kept by pointing and field, a wider frame of a pointing kept apart
  from its survey image and two asks for one pointing and field taking
  one frame; and an instance nothing answers at, over the real client,
  unreachable.

## Module Structure

| Module | Description |
|--------|-------------|
| `config.rs` | `Config`, the shared `ServerConfig` (re-exported from `rusty-photon-server-config`), the required `RpTarget`, the optional `PierCamLink` and its `PierCamUrl` (checked as the file is read), the optional `SurveyCameraConfig` with its `SurveyCameraUrl` and `SurveyTimeout` (checked as the file is read), `CliOverrides`, defaults + JSON load. |
| `setup.rs` | The BFF's own setup page: `UiHtmxDriver` (the `ConfigurableDriver` the shared crate's page runs on — validation, secrets, the `--port` pin, the `Restart` disposition) and the `/setup` routes. |
| `io.rs` | `HttpClient` trait (`#[cfg_attr(test, mockall::automock)]`) + `ReqwestHttpClient` (rusty-photon-tls CA trust + optional Basic auth). |
| `rp_client.rs` | rp's REST surface the BFF reads: the `RpApi` trait (`equipment_status`) + its reqwest impl — the seam the stream page's LED panel renders from. |
| `targets_client.rs` | `TargetsClient` trait (mockable seam) + `McpTargetsClient`: per-request `rp-mcp-client` sessions driving rp's target tools (`list_targets` / `get_target`, its `progress` and `panels` flattened / `add_target` / `update_target` / `set_goals` / `delete_target` / `get_target_context`) and reading `get_train_info`, with the `McpCallError` → `TargetsError` mapping the pages render from. |
| `flats_client.rs` | `FlatsClient` trait (mockable seam) + `McpFlatsClient`: per-request `rp-mcp-client` sessions reading `get_target_context`, each train's `get_train_info`, `list_targets` and `get_power_map`, driving `calibrator-flats`' `get_flat_training`, `delete_flat_training` and `train_flats` (its progress and cancel through `call_tool_forwarding`) through rp's catalog, and `acquire_train_lease`, `release_train_lease`, `power_up` and `power_down`, with the `McpCallError` → `FlatsError` mapping the page renders from. |
| `exposures_client.rs` | `ExposuresClient` trait (mockable seam) + `McpExposuresClient`: whether rp's `tools/list` holds `recommend_exposures`, and its call through rp's catalog, with the `McpCallError` → `ExposuresError` mapping the panel renders from. |
| `flats_training.rs` | The background training: one at a time in the process, its lease, the power-up of the train's off outputs and their power-down, `train_flats` with its progress relayed and its cancel, and the status the card renders. |
| `pages/flats.rs` | The flat-training page: the trains with a cover calibrator, their records grouped by binning and settings, the delete buttons and their query, the training form with its goal picks and **Retrain**, the status card, the origin check on its posts, and the `GET /flats`, `GET /flats/train-form`, `POST /flats/train`, `GET /flats/training`, `POST /flats/training/cancel` and `POST /flats/delete` handlers. |
| `pages/mod.rs` | The shared `layout` shell: the nav tabs, the **Pier cam** link, rp's setup link (both from `NavLinks`), the UI settings link and the night-vision toggle. |
| `pages/targets.rs` | The targets inbox: the list's head, its rows (the thumbnail and a mosaic's grid, the status, the coordinates, provenance, a line per goal with its filter's colour, bar and stale-goal flags, the integration and its ring), the review page (the sky's placeholder, the integration header, the framing view's banners, the disclosure of name, angle and notes with the PA field's inherit hint and rotator lines), the form parsing (PA tri-state), its handlers, and the `get_target_context` join. |
| `pages/targets/goals.rs` | The goals editor: the goal model, the goals card, goal chips with their progress and not-saved marks and editor rows with their menus and camera settings, what rp held (`held`) and the **Unsaved changes** banner drawn against it, the goals grouped by key from a form or fragment request, the quick fill's values, the goals `set_goals` takes, the integration header's sum, each stored goal's bar and the integration taken, which the targets list draws, and the `goal-row` and `goal-chip` fragment handlers. |
| `pages/targets/sky.rs` | The sky fragment (`GET /targets/{slug}/sky`): the facts the sky and the framing view draw from (the target, the train it is drawn with — a mosaic's own —, the angle the train frames it at, the frame or why none is drawn, the survey image rendered as a PNG data URI or the plain field and why, the target's frames), the imaging train read from rp's configuration alone, which the framing view's page names, a mosaic's panels, numbered, the compass, the scale bar and the caption, and the review page's placeholder with the loading animation the framing view's shares, and the targets list's thumbnail of the frame or the panels on the plain field, and over the survey image (`GET /targets/{slug}/thumbnail`). |
| `pages/targets/framing.rs` | The framing view (`GET /targets/{slug}/frame`): its page, answered from rp's reads alone with the placeholder that loads the view, the view (`GET /targets/{slug}/frame/view`) and its form, or why it cannot be drawn with **Retry**, a mosaic's grid and **Overlap** in the bar, the zoom's **−**, **+** and **Fit** and the `zoom` the readout draws through within the widest view, a framing's own view widened for it with its handles, the wider survey image's slot (`wider`), its route (`GET /targets/{slug}/frame/wider`) and its render at the survey image's `levels`, the handles on the frame's or grid's sides, the panels' numbers and the anchor panel a grid keeps as it grows and shrinks, the **−** left undrawn where rp would refuse it, the fold of a drag and of the handles' presses into the move and the framing, the readout (`GET /targets/{slug}/frame/readout`) drawing the frame or the panels with a mosaic's caption, saying which frames **Apply** moves, and answering the bar's grid and zoom out of band after a press, **Apply** (`POST /targets/{slug}/frame`, `update_target` with the centre and the `mosaic` block or `null`), and **Save as a new target** (`POST /targets/{slug}/frame/new`: the new target's name and fields, `add_target`, and an active original paused). |
| `pages/targets/exposures.rs` | [Suggest exposures](#suggest-exposures): the framing view's button, the panel and its form with the default parts, the suggestion's cards, the target's goals with their **Keep** boxes, what is missing when there is no suggestion, and the goals written: the suggested in the place of their filter's, beside the ones kept. |
| `sky.rs` | The sky's geometry: the gnomonic projection and the deprojection of a tangent-plane offset, a frame's corners at a train's field and angle, a mosaic's panels through `rp-targets`' `Mosaic::panels` and its extent, the image projection of the survey camera's frame or the plain field and its inverse, the framing view's `viewBox` of a single frame and of a mosaic, the widest view, the smallest view holding a part and a framing with its margin, and a zoom within a view, the share of a field two frames keep, a grid's sides and the angle it is numbered at, and the half step toward a side, rp's own panel spacing, and that half step taken back. |
| `survey_camera.rs` | `SurveyCamera` trait (mockable seam) + its impl over the `ascom-alpaca` client and the `/sky-survey/` endpoints: connect, point, ask for the field, expose, read the frame, the plate scale and the survey's name, backend and credit, one frame at a time; and `KeptFrames`, which keeps the last 32 frames by their pointing and field for every view. |
| `pages/stream.rs` | The activity stream page shell + per-event feed-card and strip-slot fragment renderers (pure `EventEnvelope → Html` functions). |
| `sse_proxy.rs` | `/stream/events`: rp SSE client (incremental frame parser), envelope→fragment translation, cursor passthrough, shutdown token; and `/targets/imaging`, the targets list's **Imaging now** stream and the light frame each connection's pill shows. |
| `pages/targets/tonight.rs` | `get_night`'s answer, each row's Tonight cell, the Moon's marks on goal lines, and what the night gives tonight's order and the **Up tonight** chip. |
| `pages/targets/choice.rs` | The list's controls (the chips, the search and the sort), the query and button body that carry them, and the address the list names. |
| `assets.rs` | `include_str!` of `assets/app.css` + `assets/htmx.min.js` + `assets/htmx-ext-sse.js` + `assets/framing.js` + `assets/nav.js`; asset routes. |
| `lib.rs` | `build_router`, `AppState` (the rp state, `pier-cam`'s page, the survey camera, the setup pages, the SSE shutdown token), `AppState::nav_links`, `RpState::setup_link`, the `/` redirect, public exports. |
| `main.rs` | CLI (clap) + tracing init; lifecycle owned by `ServiceRunner` (axum — or `rusty_photon_tls::server::serve_tls` when `server.tls` is set — with the optional `rp_auth` layer, graceful shutdown, SSE shutdown token). |

## References

- Targets inbox, rp-side contract: [`rp.md` § Target Store](rp.md#target-store); MCP client construction: [ADR-017](../decisions/017-standard-mcp-client-construction.md)
- Flat training, provider-side contract: [`calibrator-flats.md` § Tools](calibrator-flats.md#tools)
- Suggested exposures, provider-side contract: [`exposure-model.md` § The recommendation](exposure-model.md#the-recommendation)
- Chosen UI direction + stack: [`docs/plans/ui-design/mocks/README.md`](../plans/ui-design/mocks/README.md)
- The setup pages the BFF's own `/setup` and rp's are served by: [`docs/crates/rusty-photon-setup.md`](../crates/rusty-photon-setup.md)
- HTTP-client / mockall pattern: [`sentinel.md`](sentinel.md)
- Lifecycle: [`docs/skills/service-lifecycle.md`](../skills/service-lifecycle.md) "Plain axum service"
