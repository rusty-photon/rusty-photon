# Authoring Workflow Documents

A **workflow document** is a JSON file that describes an imaging session —
the procedure to run, the reactive rules that watch over it, and the state
it keeps — executed by the generic
[`session-runner`](../services/session-runner.md) orchestrator against
[`rp`](../services/rp.md)'s MCP tool catalog. Four first-party
documents ship with `session-runner` (`deep_sky.json`, `sky_flat.json`,
`night_flats.json` and `exposure_model.json`, in
`services/session-runner/workflows/`); this
guide is for writing your own, or adapting one of those.

This is the *author's* reference: the format, the expression language, and
the habits that make a document survive a real night. The engine's exact
semantics (evaluation pins, trigger pump internals, event plumbing) are
specified in [`session-runner.md`](../services/session-runner.md) — link
targets are given throughout. The machine-checkable contract is the
published JSON Schema,
`services/session-runner/schema/workflow-v1.schema.json`.

Three rules shape everything below (the engine's tenets):

1. **Documents describe procedure and reaction — never choice or
   safety.** Target and filter *choice* is `rp`'s planner
   (`get_next_target`, `record_exposure`); safety is `rp`'s alone and a
   document cannot express, delay, or override it.
2. **Position is derived, not stored.** After a crash or interruption the
   engine re-executes your document from the top against the persisted
   state. Documents must be written *re-entrant* — see
   [The re-entrancy contract](#the-re-entrancy-contract).
3. **Everything validates before anything moves.** Schema, tool catalog,
   and parameters are all checked before the first instruction runs;
   `POST /validate` gives you the same check while you write.

## How a document runs

`session-runner` is an MCP client of `rp`. A run is started *at*
`session-runner` — by an operator, `ui-htmx`, or a scheduler — naming
the document and its parameters:

```sh
curl -s localhost:11171/runs \
  -d '{ "workflow": "deep_sky", "params": { "train_id": "main" } }'
# → { "run_id": "run-6f1c0e2a…", "session_id": "session-20260903-193201-3f9a" }
```

`session-runner` loads and validates the document (schema, live tool
catalog, parameters), connects to `rp`'s MCP server at its configured
`mcp_server_url`, executes the tree, and records the outcome:
`GET /runs/{run_id}` reports `running`, `paused`, `complete`, `failed`,
or `stopped`, with the document's `session.report.*` values once it
ends, and `POST /runs/{run_id}/stop` ends it at the next safe point.
One `session-runner` instance runs whichever document it is asked to —
different session types are different requests, not different services.
`rp` needs no registration to serve a run and keeps none
([`session-runner.md`](../services/session-runner.md) § Runs).

## Document anatomy

```jsonc
{
  "version": 1,
  "name": "my-workflow",                  // must match the file stem, '_' → '-'
  "description": "One paragraph of what this session does.",
  "parameters": { /* declared inputs — see below */ },
  "estimated_duration": "8h",             // optional; advisory, for the document's readers
  "max_duration": "14h",                  // optional; advisory — nothing enforces it
  "on_unsafe": "pause",                   // optional; "pause" (default) or "continue" — see Safety
  "triggers": [ /* reactive rules — see Triggers */ ],
  "root": { "sequence": [ /* the procedure — see Instructions */ ] }
}
```

- `version` is the format version; the engine rejects versions it does not
  implement.
- `estimated_duration` / `max_duration` are advisory: parsed and
  validated as durations, enforced and reported by nothing. Keep them
  honest for the next reader.
- `on_unsafe` is how your run reacts to `rp`'s unsafe transition
  ([Safety](#safety-what-your-document-cannot-do)).
- Durations everywhere in a document are humantime strings (`"300s"`,
  `"1h30m"`) matching the schema's surface pattern.

### Parameters

Every input your document takes is declared up front. Each parameter has a
`type` — `string`, `integer`, `number`, `boolean`, `duration`, or `array` —
and either `required: true` or a `default`, and may say `nullable: true`:

```jsonc
"parameters": {
  "train_id":   { "type": "string", "required": true },
  "exposure_duration": { "type": "duration", "default": "300s" },
  "max_frames": { "type": "integer", "default": 0 },
  "filters":    { "type": "array", "required": true },  // e.g. [ { "name": "L", "count": 20 }, … ]
  "gain":       { "type": "integer", "required": true, "nullable": true }
}
```

- A document names the optical trains it works with, never a camera
  or a wheel: it names its imaging train in `train_id`, and guides on
  `rp`'s guiding train through its `guide` parameter. `session-runner`
  leases that train, the guiding train with it when the run guides,
  and `rp` resolves each train's camera and wheel; a call on any other
  train is refused. A document that declares no `train_id` is leased
  every train, as a night is
  ([session-runner.md § The run's lease](../services/session-runner.md#the-runs-lease)).
- Supplied values (the `POST /runs` body's `params`) are type-checked at
  the start; unknown or missing
  required parameters fail the session before anything moves.
- `nullable: true` makes JSON `null` a value of the parameter as well as
  its type's values; without it, `null` fails the type check. A required
  nullable parameter must still be supplied — `null` counts as supplied,
  leaving it out does not — so a run says `null` on purpose. A nullable
  parameter's `default` may be `null`. `sky_flat.json`'s camera settings
  are required and nullable: `null` names a property the camera does not
  have, and passes to `capture` as `null`, which leaves the camera's own.
- Names beginning with `_` are reserved for the engine (`params._recovery.*`
  arrives on a resume).
- An `array` parameter is opaque — element shapes are not declared, so a
  malformed element surfaces as a loud expression error at run time, not at
  load. Keep array elements simple and document their shape in the
  parameter's surrounding description.
- `duration` values stay humantime *strings*: convert with `seconds()` when
  you need to do math on them, and `humantime()` to build a tool argument
  back from a number (see [Expressions](#expressions)).

## Instructions

The procedure tree is built from nine instruction types. Every instruction
is an object with exactly one discriminant key, plus the optional common
keys `id` (names the instruction in logs and errors) and `once` (see
[re-entrancy](#the-re-entrancy-contract)). Unknown keys are validation
errors — a misspelling can never silently no-op.

### `tool` — call an MCP tool

```jsonc
{ "tool": "capture",
  "args": { "train_id": { "$expr": "params.train_id" },
            "duration": "300s" },
  "retry": { "max_attempts": 3, "backoff": "10s" } }
```

Argument values are **literal JSON by default**; a computed value is
wrapped as `{ "$expr": "<expression>" }`, and only as a *direct* argument
value — a `$expr` nested inside a literal is a validation error. Literal
arguments are type-checked against the tool's schema at load; every tool
name must exist in `rp`'s live catalog. A tool error (after any `retry`)
raises a workflow error that propagates to the nearest enclosing `try`.
A document names no `lease_id`: the engine passes the run's train lease
on every call whose tool takes one, and a document that names it in
`args` fails validation
([session-runner.md § The run's lease](../services/session-runner.md#the-runs-lease)).
When the lease ends under a call, at the unsafe transition say, the
engine takes it again: a call `rp` refused itself goes again, and a
provider tool that met the end inside its own work, a `take_flats`
part-way through its filters, raises a workflow error, so the
instruction's `retry` and an enclosing `try` decide whether it runs
again.

### `sequence` — ordered container

```jsonc
{ "sequence": [ /* instructions, in order */ ] }
```

There is deliberately no parallel container: concurrency in this domain is
device-level and already lives inside `rp`'s tools.

### `repeat` — loop

```jsonc
{ "repeat": { "while": "session.frames < params.max_frames",
              "max_iterations": 20000 },
  "body": [ /* instructions */ ] }
```

Exactly one of `count` (integer or `$expr`), `while` (checked **before**
each pass), or `until` (checked **after** each pass — the body always runs
at least once). `max_iterations` is **required** with `while`/`until`;
running out of budget is not an error — the loop completes with
`result.converged = false` and your document decides whether that is fatal
(`if` + `fail`) or survivable (`log`, partial report). Prefer `while` when
the condition can already be satisfied on entry (a resumed session!), so a
completed loop re-runs zero passes rather than one.

### `if` — conditional

```jsonc
{ "if": "result.hfr > session.baseline_hfr * 1.2",
  "then": [ /* … */ ],
  "else": [ /* optional */ ] }
```

### `set` — write the blackboard

```jsonc
{ "set": { "session.frames": "session.frames + 1",
           "session.report.total_frames": "session.frames + 1" } }
```

Keys must be `session.*` paths; values are always expressions. All values
are evaluated **before** any key is written, so a `set` cannot read its own
writes (note the example computes `frames + 1` twice), and keys within one
`set` must not overlap (`session.a` alongside `session.a.b` is rejected).
Each `set` is persisted atomically before the next instruction runs —
`set` is the *only* way state survives an instruction boundary or a crash.

### `try` — cleanup and error handling

```jsonc
{ "try": [ /* body */ ],
  "catch": [ /* optional; error.message / error.instruction_id / error.tool in scope */ ],
  "finally": [ /* optional; always runs */ ] }
```

`finally` runs whether the body succeeded, failed, or was cancelled by
safety — but after a safety cancellation `rp` is refusing gated calls,
so `finally` tool calls that move the mount or expose the optics fail
with the safety error (they are run best-effort and logged, never
masking the original error). `catch` handles the error unless it
re-raises via `fail`.

Triggers stay active while a `finally` runs, and one that fails there
ends it: the steps after that point do not run, even where each has a
`try` of its own. When every step of a `finally` must run, wrap the body
of each trigger that can fire there in `try`, or gate the trigger with
`while` on a flag that the `finally`'s first instruction sets (and that
the start of the root clears, for a resume).

### `fail` — raise a workflow error

```jsonc
{ "fail": { "message": "'exposure never converged'" } }
```

`message` is an *expression* — quote it (single quotes inside JSON strings
are the ergonomic choice) for a fixed string. Forgetting the quotes is the
classic first authoring error: `"message": "exposure never converged"`
parses as an expression and fails with a parse error at load (loudly, at
least).

### `wait` — pause at a safe point

```jsonc
{ "wait": { "duration": "30s" } }
{ "wait": { "duration": { "$expr": "params.no_target_wait" } } }
{ "wait": { "until_event": "guide_settled", "timeout": "5m" } }
{ "wait": { "until": "seconds_until(session.flip_at) <= 0",
            "poll_interval": "10s", "timeout": "2h" } }
```

Exactly one of `duration`, `until_event` (an `rp` event name), or `until`
(re-evaluated every `poll_interval`). `until_event` and `until` require a
`timeout`, whose expiry raises a workflow error. Two author-relevant
subtleties:

- **A pause can be a parameter.** `wait.duration` is a literal or an
  `{"$expr": …}` wrapper evaluated as the wait begins, which must yield a
  duration string: `{ "$expr": "params.no_target_wait" }` pauses for a
  `duration` parameter, as `deep_sky.json`'s target-less wait does. A
  computed value that is not a duration string, or is longer than 24
  hours, fails the run at the wait. `timeout` and `poll_interval` are
  literals.
- An `until_event` wait matches events received since the **run started**,
  not since the wait began — an event emitted during an earlier instruction
  still satisfies a later wait. Triggers keep firing during waits.

### `log` — operator-visible message

```jsonc
{ "log": { "level": "info", "message": "session over",
           "values": { "total_frames": "session.report.total_frames" } } }
```

`level` is `debug` (default), `info` or `warn`; use `info` only where the
operator derives clear value, and `warn` for a failure the run goes on
from that the operator should look into (the workspace logging rule).
`values` entries are expressions.

### Reserved: `script`

`{ "script": … }` is reserved for a future sandboxed Luau handler node and
rejected by v1 validation with an explicit reservation error.

### `result` scoping

`result` is the structured result of the most recently completed
result-producing instruction: `tool` calls produce their result; a
completed `repeat` produces `{ iterations, converged }`; `set` / `log` /
`wait` leave `result` unchanged; containers leave whatever the last
instruction inside them left. `result` is transient by design — anything
worth keeping across instructions (or a crash) is copied to the blackboard
with `set`, which makes your resume semantics visible in the document
itself. Full rules: `session-runner.md` § `result` scoping.

## Triggers

Triggers are the reactive overlay — cross-cutting rules evaluated while the
procedure runs:

```jsonc
{
  "id": "refocus-on-hfr-degradation",
  "on": { "event": "frame_measured" },
  "when": "event.hfr != null && has(session.baseline_hfr) && session.baseline_frame == event.frame && event.hfr > session.baseline_hfr * 1.2",
  "while": "session.imaging == true",
  "cooldown": "15m",
  "do": [ /* instructions, same vocabulary as the tree */ ]
}
```

- `on` names the source: `{ "event": "<rp event name>" }` (the envelope's
  payload becomes `event.*`), `{ "poll": { "tool": …, "args": …,
  "interval": "30s" } }` (the tool result becomes `event.*`), or the
  synthetic `{ "event": "correction_requested" }` fired when a tool result
  carries a correction.
- `when` gates at event time; `while` gates at *fire* time — use a
  blackboard flag (`session.imaging`) flipped by the procedure to scope a
  trigger to a phase. A gate that errors or yields a non-boolean **fails
  the session**: write robust gates with `has()` and guards, not optimism.
- `once` fires at most once per session; `cooldown` sets a minimum interval
  between firings. Both are recorded when the action **completes** — an
  action cut short by a crash does not count as fired.
- Trigger actions never preempt an in-flight instruction. They run at
  **safe points** — after the current instruction, or continuously during a
  `wait`. A document cannot cut an exposure or any other instruction
  short, not even through a trigger on a correction in a tool result
  (`correction_requested`). `rp`'s built-in tools return no correction;
  only a tool provider's result can carry one.
- An uncaught error in a `do` block fails the session, even when the
  action ran inside a `try`: that `try`'s `catch` handles only its own
  body's errors, and its `finally` still runs. A trigger that must
  not take the night down wraps its body in `try` with a logging `catch` —
  the shipped deep-sky document does exactly this around `focus_train`
  (a failed refocus degrades the night; ending it would be worse).
- A poll's first cycle is due one `interval` after the run starts; a
  failing poll call logs at `debug!` and skips the cycle.

Full pump semantics (queuing order, gate timing, occurrence counters):
`session-runner.md` § Triggers.

## Expressions

Expressions are strings in a small, pure, CEL-style language. They appear
in `if` / `when` / `while` / `until` conditions, `set` values, `$expr`
wrappers, `fail.message`, and `log.values`.

**Namespaces:**

| Namespace | Contents | In scope |
|-----------|----------|----------|
| `params.*` | Run parameters (plus `params._recovery.*` on a resume) | everywhere |
| `session.*` | The blackboard — yours to write via `set` | everywhere |
| `result.*` | The last structured result | everywhere |
| `event.*` | The firing's payload / poll result | trigger `when` / `while` / `do` only |
| `error.*` | `message`, `instruction_id`, `tool` | `catch` / `finally` only |

Referencing `event.*` or `error.*` outside their scope is a load-time
validation error.

**Types and operators.** Values are `null`, booleans, f64 numbers, strings,
and JSON arrays/objects from tool results (member access and indexing
only). Operators: `== != < <= > >=`, `+ - * / %`, `&& || !`, `?:`,
parentheses. Functions: `abs`, `min`, `max` (2+ args), `clamp(x, lo, hi)`,
`floor`, `ceil`, `round`, `seconds("1m30s")` → number, `humantime(secs)` →
string, `has(path)`, and `seconds_until("<RFC3339>")` — the one sanctioned
clock read, for dawn/flip math.

**The rules that bite.** The language is deliberately strict — silent
null-propagation in a system that moves telescopes is worse than a loud
2 a.m. error:

- **Missing paths read as `null`, and `null` in arithmetic or ordered
  comparison raises.** Guard with `has()`:
  `has(session.x) && session.x > 0` is sound because `&&`
  short-circuits. The idiomatic initializer is
  `"session.x": "has(session.x) ? session.x : 0"` — which is also what
  makes a document resume-safe (see below).
- **No truthiness.** `&&` / `||` / `!` and `?:` conditions require actual
  booleans; `if: "session.frames"` is an error, write
  `session.frames > 0`.
- **Arithmetic and `<` / `>` are numbers-only.** `+` does not concatenate
  strings; strings compare only with `==` / `!=`.
- **Comparisons don't chain.** `a < b < c` is a parse error —
  parenthesize what you mean.
- **Division / remainder by zero raises**, and any result outside the
  finite f64 range raises at the producing operation. Guard divisors:
  the flats documents write
  `session.median_adu == 0 ? session.duration * 2 : session.duration * (session.target_adu / session.median_adu)`.
- **`%` follows the dividend's sign.** Normalizing an hour angle or RA
  needs the double-mod idiom the sky-flat document uses:
  `((x % 24) + 24) % 24`.
- **Number literals are JSON-style and unsigned** (`0.5` not `.5`, no hex,
  no `_` separators; `-` is the unary operator). Strings take `'…'` or
  `"…"` with the JSON escape set; single quotes avoid escaping inside JSON
  documents.
- **Durations are strings until you convert them.**
  `seconds(params.exposure_duration)` for math; `humantime(session.duration)` to
  hand a number back to a tool argument. Exposure limits from
  `get_camera_info` arrive as humantime strings too — convert once into
  the blackboard, do arithmetic on numbers, convert back at the tool call.
- Field names that collide with reserved words or contain unusual
  characters are reachable by indexing: `result['null']`,
  `params.filters[0]['count']`.

Everything effectful is an instruction; anything algorithmic beyond this
belongs in an `rp` tool. If an expression is getting clever, the design
question is usually "which tool should compute this?".

## State: the blackboard and the report

`session.*` is your document's only mutable state. It is a JSON object,
persisted atomically after every mutation, keyed by the session id — it
survives crashes, safety interruptions, and `rp` restarts, and is deleted
when the session completes. Keys under `session._*` are the engine's
(once-markers, trigger bookkeeping) and cannot be written by documents.

By convention, accumulate your session's summary under `session.report.*`:
the run's `outcome` on `GET /runs/{id}` carries everything under it (plus
the fixed `workflow` / `outcome` / `error` keys). The shipped sky documents
report `report.total_frames`; the sky-flat document adds
`report.window_over` so the operator can tell a full run from a truncated
one.

## The re-entrancy contract

The engine never persists "where it is" in the tree. On a resume — the
safe transition after a safety pause, `rp` back after an outage, or a
`session-runner` restart — it reloads the blackboard and re-executes the
document **from the root**. The contract your document must satisfy:

> Running the document from the top with the persisted blackboard and the
> current device state must converge to *continuing* the session, not
> redoing completed work.

Three tools, in order of preference:

1. **Dispatch-driven loops.** A capture loop that asks `get_next_target`
   after every frame is naturally re-entrant — `rp` derives each target's
   progress from the frames `capture` already wrote (and the
   filter-batching tie-break reads the wheel), so the frames on disk *are*
   the planner's resume state and nothing in the document has to
   remember them. This is how `deep_sky.json` resumes with **zero**
   once-markers.
2. **Idempotent procedure.** Steps that are safe to repeat simply re-run:
   unpark on an unparked mount is a no-op, `set_tracking` and `set_filter`
   re-assert state, `start_cooldown` adopts the rung a cooler already
   holds, a slew recomputed from live data re-points.
   `sky_flat.json`'s entire pointing preamble re-runs on every resume —
   including a fresh LST, so it re-points correctly however long the
   outage was.
3. **`once` markers** for steps that are genuinely not repeatable:

   ```jsonc
   { "tool": "calibrator_on", "args": { "calibrator_id": "flat-panel" },
     "once": "panel-on" }
   ```

   Recorded on *successful* completion (a failed instruction re-runs);
   skipped on re-execution, leaving `result` unchanged — so the next
   instruction must not assume it just ran. Keys are unique per document.
   A document that needs many once-markers is usually missing a dispatch
   loop.

The idioms that make counters and cursors resume-safe:

- **Guarded initialization** — never reset state unconditionally:

  ```jsonc
  { "set": { "session.filter_index": "has(session.filter_index) ? session.filter_index : 0" } }
  ```

- **Totals-traversal over an array parameter** — a cursor plus a `has()`
  gate; one past the end reads `null`, `has()` turns false, the loop ends:

  ```jsonc
  { "repeat": { "while": "has(params.filters[session.filter_index])",
                "max_iterations": 64 },
    "body": [ /* …use params.filters[session.filter_index]… */
              { "set": { "session.filter_index": "session.filter_index + 1" } } ] }
  ```

- **The index-marker reset** — per-iteration state that must reset when the
  cursor moves but survive a resume at the same cursor. From
  `sky_flat.json` (a per-filter frame count):

  ```jsonc
  { "set": {
      "session.flat_count": "has(session.flat_count) && session.counting_index == session.filter_index ? session.flat_count : 0",
      "session.counting_index": "session.filter_index" } }
  ```

  Because `set` evaluates before writing, `session.counting_index` on the
  right-hand side is the *previous* pass's value — a fresh filter resets
  the count, a resumed one keeps it.

- **Branching on recovery** when re-acquisition is wanted regardless of
  state — `deep_sky.json` nulls its current target so the dispatch loop
  re-slews, re-focuses, and re-centers before the next frame:

  ```jsonc
  { "if": "has(params._recovery.reason)",
    "then": [ { "set": { "session.target_name": "null",
                         "session.imaging": "false" } } ] }
  ```

  A *correct* document does not need `params._recovery.*` — resume must
  work from state alone — but it may use it to be smarter.

A resume keeps the run's `session_id`, so the blackboard is found; the
planner derives each target's progress from the frames on disk, so
dispatch-driven documents continue where the night left off
(`rp.md` § Progress derivation).

## Safety (what your document cannot do)

On an unsafe transition `rp` — never the document — cancels the
in-flight call (it fails with `cancelled: safety`), aborts exposures,
stops guiding, parks the mount, closes every cover, and refuses every
further gated call with the safety error until conditions are safe
again. The engine tells your run of the transition even when none of
its calls failed, a run sitting in a `wait` included, and your document
chooses what it means with `on_unsafe`:

- `"pause"`, the default, for a document whose frames need the sky. The
  mount `rp` parked and the cover it closed are no place to take lights,
  so the run pauses at its next safe point, and a run started while the
  roof is shut waits for it to open before its first instruction.
- `"continue"`, for a document of darks, bias and panel flats, which
  need neither: the run carries on through the spell and can finish. It
  still pauses if it reaches a call that needs the sky while the roof is
  shut, since `rp` refuses that call.

A paused document
experiences the pause as follows: trigger evaluation stops, the tree
unwinds *without* running `finally` blocks (the run is not over — a
`finally` that warmed the camera on every passing cloud would
thermal-cycle the sensor for nothing), the blackboard is kept, and the
engine waits in-process for safe conditions. When they return, it
re-executes the document from the root with
`params._recovery.reason = "safety_interruption"` and the re-entrancy
contract takes over. An `rp` outage pauses the same way
(`"rp_outage"`, bounded by `session-runner`'s `rp_outage_grace`), and a
`session-runner` restart resumes the run by itself (`"engine_restart"`).
`rp` opens no cover again on the safe transition, so a document whose
frames need the sky opens its train's cover at every start, an
idempotent step that every resume re-runs, as both shipped sky documents do
([session-runner.md § `deep_sky.json`](../services/session-runner.md#deep_skyjson-the-night-cycle-document)).
A run of a night resumes the same way when the roof reads safe within
`night.secure_after` of its pause. A run paused longer ends the night's
session instead: the night stops it, at once and without its `finally`
blocks, then warms, parks and powers the rig down, and once the roof reads open starts a new session, which
powers the rig up, cools it and starts your run again from its
beginning, with an empty blackboard
([session-runner.md § Sessions](../services/session-runner.md#sessions)).
Choose the reaction with `on_unsafe`, not with triggers: a trigger on
`safety_changed` may `log`, but pausing and resuming is the engine's,
and a document that scripts its own would re-implement it.

## Validation and the authoring loop

`POST /validate` on `session-runner` runs the schema and catalog layers
and returns every finding with a JSON-Pointer location (and a byte span
into the expression when the finding is inside one):

```jsonc
// request — exactly one of:
{ "document": { …inline document… } }
{ "workflow": "my_workflow" }            // a file in workflows_dir

// response:
{
  "valid": false,
  "errors": [
    { "pointer": "/root/sequence/3/args/gain", "message": "…" },
    { "pointer": "/triggers/0/when", "message": "…",
      "expr_span": { "start": 4, "end": 11 } }
  ],
  "catalog_validation": "checked"        // or "skipped: <reason>"
}
```

Catalog validation (tool names, literal argument types, required tool
parameters) needs a reachable `rp`; standalone `/validate` uses the
configured `mcp_server_url` and says so when it can only run the schema
layer. `POST /runs` always runs all layers — an invalid document fails the
session before any hardware moves.

The same endpoint is the hook for CI on a shared workflow repository and
for LLM-assisted authoring: the JSON Schema is a validatable generation
target, and `/validate` closes the loop — generate, validate, repair,
repeat. Nothing an LLM (or anyone) writes runs until it passes all three
layers and someone starts a run naming it (`POST /runs`).

Practical loop while writing by hand:

1. Copy the nearest shipped document (`services/session-runner/workflows/`).
2. Edit; keep `name` = file stem with `_` → `-` (the golden test enforces
   this for shipped documents).
3. `curl -s localhost:11171/validate -d '{"workflow": "my_workflow"}' | jq`
   until `valid: true`.
4. Dry-run against a simulator rig (OmniSim) before pointing it at glass.

## Worked examples: the shipped sky documents

Each shipped document is also a teaching artifact — the two sky
documents below together cover the format's range. All four live in
`services/session-runner/workflows/` and are dissected in
`session-runner.md` § Example Documents. The third, `night_flats.json`,
is a short loop a night runs at each session's end: it asks `rp`'s
`get_flats_needed` which flats the session's lights still need and
calls the `calibrator-flats` provider's `take_flats` once per group,
and the provider remembers the timing per train, filter, binning and
camera settings ([`calibrator-flats.md`](../services/calibrator-flats.md)).
The fourth, `exposure_model.json`, is four calls in turn, each in a `try`
of its own so that one that fails leaves the others: it keeps the
`exposure-model` provider's figures current at each session's end
([`exposure-model.md`](../services/exposure-model.md)).

### `deep_sky.json` — the dispatch loop and the trigger overlay

The classic night: `start_cooldown` → dispatch loop
(`get_next_target` → with no target, park, close the cover and wait
`no_target_wait`, opening the cover again at the next target →
filter change on plan rotation → a refocus once `refocus_every` frames
have been taken → acquire on target change: unpark, slew, focus,
center → a wait in the frame's place while the cooldown still runs →
one capture per pass, answered at
download so the next exposure starts while `rp` writes, measures and
solves the frame → `record_exposure` → a re-centre at the next pass
once a frame has drifted)
→ park, with `start_warmup` and the cover's close in a `finally`.
Demonstrates:

- delegating *choice* to the planner and re-asking after every frame —
  target switching, plan rotation, and `end_of_session` all come from
  `rp`, not document logic;
- phase-scoping triggers with a `while session.imaging == true` gate;
- the trigger shapes that ship: event-sourced refocus rules (by HFR
  with a `cooldown`, by focuser temperature), an
  event-sourced drift rule that makes a re-centre due when a frame's
  solve puts it too far off its target, event-sourced
  guiding rules, an event-sourced meridian-flip rule that acknowledges
  the flip `rp` reports due and then, inside its `do` block, reads
  `get_meridian_status` in a bounded `repeat` until `last_flip` names
  its flip's outcome — a read answers however the flip ended, where an
  `until_event` wait matches one event name and would sit out its
  timeout on the other — and a `poll` rule that acquires the target
  again past the meridian when `rp` runs no meridian flip watch;
- resilient triggers (`try` + logging `catch` around `focus_train`);
- overlapping a slow process with the work that does not need it: the
  first acquisition runs while the sensor cools, and only the light
  frame waits, by skipping its capture for a pass rather than in one long
  `wait`, so the planner and the triggers stay in charge
  during the hold;
- recovery branching (`params._recovery.reason` → re-acquire);
- zero `once` markers — dispatch state is the frames on disk, from
  which `rp`'s planner derives each target's progress.

### `sky_flat.json` — adaptive convergence against a moving target

Twilight flats at the zenith: point from live LST, tracking off, per
filter capture-and-rescale after *every* frame while the sky brightens or
dims. Demonstrates:

- computed pointing (`get_local_sidereal_time` → the mod-24 idiom →
  `slew`);
- flats taken as the lights were: required `binning`, `readout_mode`,
  `gain` and `offset` parameters, the last three nullable, passed to
  every `capture`;
- operator bounds intersected with device limits (`max(…)` / `min(…)` on
  `get_camera_info`'s humantime limits);
- a value computed once, on the run's first frame, under a `has()` gate:
  the target and the band come from the `max_adu` `get_camera_info`
  reports after that frame has put the camera in the run's readout mode,
  and a resumed run keeps them;
- rescale-always adaptation with in-band accept/discard — the loop shape
  for a light source that will not hold still;
- the twilight-window state machine at the clamp rails (dusk waits for a
  bright sky at the floor, ends on a dark sky at the ceiling; `dawn: true`
  swaps the reactions);
- graceful degradation: a closed window or an exhausted attempt budget
  ends the run with a partial report (`report.window_over`) instead of
  failing — partial flats are usable;
- the index-marker reset idiom for the per-filter counter.

Running it well — when in the twilight, where to point, narrowband and
broadband as separate runs, and how to judge the flats — is
[docs/skills/sky-flats.md](../skills/sky-flats.md).

## Authoring checklist

Before a document earns a night:

- [ ] `POST /validate` is clean, with catalog validation `"checked"`
      against the rig's real `rp` (its tool surface is what counts).
- [ ] Every `repeat` has the right bound — and `while` rather than
      `until` wherever the condition can be true on entry (resume!).
- [ ] Every division has a zero-guard; every read of maybe-absent state
      has a `has()` guard or a guarded initializer.
- [ ] Fixed strings in `fail.message` are quoted (`"'like this'"`).
- [ ] State that must survive a crash is in `session.*`, written by `set`
      at the moment it becomes true — `result` does not survive.
- [ ] The thought experiment: kill the process after *any* instruction,
      re-run from the top — does the document continue rather than
      repeat? (Check every unconditional `set … = 0` and every
      non-idempotent tool call; that's where the bugs live.)
- [ ] Triggers that must not end the session, or cut a `finally` short,
      wrap their bodies in `try`.
- [ ] `on_unsafe` is `"continue"` only if nothing the document does
      needs the sky.
- [ ] The session's outcome is legible from `session.report.*`.
- [ ] `estimated_duration` / `max_duration` reflect the real session —
      advisory, but the next reader will trust them.
- [ ] Dry-run against OmniSim (see
      [`docs/references/omnisim.md`](omnisim.md)) before real equipment.
