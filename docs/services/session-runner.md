# session-runner — Generic Workflow Orchestrator Design

## Overview

`session-runner` is an orchestrator — an MCP client of `rp` — that
executes **workflow documents**, declarative JSON descriptions of an
imaging session, against `rp`'s MCP tool catalog. One generic engine
replaces the need for a hand-written Rust orchestrator per session type:
the deep-sky night and the twilight sky-flat session are documents, not
binaries. Rust MCP clients of `rp` remain first-class: `polar-align` is
an orchestrator in its own right, and `calibrator-flats` is a tool
provider whose `take_flats` a document calls like any other catalog
tool ([`calibrator-flats.md`](calibrator-flats.md)). The DSL is an
addition, not a replacement.

When its configuration carries a `night` block, `session-runner` also
runs the rig's night in sessions: a session powers the rig up through
`rp`, starts the configured documents one after another, and at its end
ends whatever run is active and powers the rig down. The first starts
at dusk, and one ends at dawn, once its runs are done, or once an unsafe
spell has kept its run paused past a grace, after which another starts
once the roof reads open, each under one train lease on every train and the
mount ([Night Schedule](#night-schedule)).

### Tenets

1. **Documents describe procedure and reaction, never choice or safety.**
   Target/filter selection is delegated to `rp`'s planner tools; safety
   enforcement belongs exclusively to `rp` and cannot be expressed, delayed,
   or overridden by a document. A document declares only how it reacts to
   `rp`'s unsafe transition (`on_unsafe`), which changes nothing `rp`
   enforces.
2. **Position is derived, not stored.** The engine never persists "where it
   is" in the tree. Resume re-executes the document from the root against
   the persisted blackboard and live device state; documents are written
   re-entrant (see [Re-entrancy Contract](#re-entrancy-contract)).
3. **Everything validates before anything moves.** A document is checked
   against the workflow schema, and every tool call in it is checked against
   `rp`'s live tool catalog, before the first instruction runs. Authoring
   errors surface at load, at the `/validate` endpoint, or at session start
   — never in the middle of the night.
4. **Expressions are pure — with one sanctioned exception.** The bounded
   expression language reads document state and computes values. It cannot
   perform I/O, call tools, or loop. The single sanctioned observation of
   the outside world is `seconds_until()`, which reads the engine clock at
   evaluation time — dawn/flip math is impossible without it (see
   [Expressions](#expressions)). Everything else effectful is an
   instruction.
5. **The document format is the API.** The published JSON Schema is the
   contract for hand-authors, the future `ui-htmx` editor, and LLM
   generation alike. The engine's internals may change; the format versions
   deliberately.

## Architecture

`session-runner` is a standalone HTTP service and a session-less MCP
client of `rp`. An operator, `ui-htmx`, or a scheduler starts a
run with `POST /runs`, and the service's own night schedule starts the
night's runs the same way; the engine connects to `rp`'s MCP server, drives
the session with tool calls under a train lease
([The run's lease](#the-runs-lease)), and owns the run end to end — it pauses on
a safety stop or an `rp` outage, resumes in-process, and records the
outcome where it started (`GET /runs/{id}`). Nothing is posted back to
`rp`, which has no notion of a session. In addition, `session-runner`
subscribes to `rp`'s SSE event stream to feed trigger evaluation.

```
  operator / ui-htmx /          session-runner (generic orchestrator)        rp (equipment gateway)
  scheduler                     ┌────────────────────────────────────┐       ┌────────────────────┐
                    POST /runs  │  load document                     │       │                    │
  ─────────────────────────────►│  validate vs schema + tools ◄──────┼───────┤  MCP /mcp          │
                                │  load/restore blackboard           │       │   tools/list       │
                                │  execute procedure tree ───────────┼──────►│   tools/call       │
                                │   ├─ instructions                  │       │                    │
                                │   └─ trigger actions               │       │                    │
                                │  evaluate triggers ◄───────────────┼───────┤  SSE /api/events/  │
                                │  pause on safety / rp outage,      │ events│      subscribe     │
  GET /runs/{id}                │  resume in-process                 │       │                    │
  ◄─────────────────────────────┤  run state + outcome               │       │                    │
  POST /runs/{id}/stop ────────►│                                    │       │                    │
                                └────────────────────────────────────┘       └────────────────────┘
```

### Port

11171 (configurable) — next to `calibrator-flats` (11170),
`polar-align` (11172) and `focus-model` (11173).

## Workflow Documents

A workflow document is a single JSON file. Top-level structure:

```jsonc
{
  "version": 1,
  "name": "deep-sky",
  "description": "Classic multi-target deep-sky imaging session",
  "parameters": {
    "camera_id":   { "type": "string", "required": true },
    "focuser_id":  { "type": "string", "required": true },
    "dither_every": { "type": "integer", "default": 3 }
  },
  "estimated_duration": "8h",
  "max_duration": "12h",
  "on_unsafe": "pause",
  "triggers": [ /* trigger objects — see Triggers */ ],
  "root": { "sequence": [ /* instructions — see Instructions */ ] }
}
```

| Field | Meaning |
|-------|---------|
| `version` | Format version. The engine rejects documents whose version it does not implement, naming the supported version(s) in the error. |
| `name` / `description` | Identification for logs, events, and the run's `outcome` payload on `GET /runs/{id}`. |
| `parameters` | Declared run parameters. Each has a `type` (`string`, `integer`, `number`, `boolean`, `duration`, `array`), and either `required: true` or a `default`. `nullable: true` lets a parameter's value be JSON `null` as well as its type: a required nullable parameter must still be supplied, so a run states `null` rather than leaving it out (`sky_flat.json`'s `gain` is one: `null` for a camera without a `Gain`). Values supplied in the `POST /runs` body's `params` are type-checked against the declaration; missing required parameters fail validation before anything runs. Available to expressions as `params.*`. Names beginning with `_` are reserved for the engine — declaring one is a validation error. An `array` parameter is an opaque JSON array in v1 — no element shape is declared, so element errors surface as loud expression errors at run time (see [Limits of format version 1](#limits-of-format-version-1)). Durations stay humantime strings — expressions read them via `seconds()`. |
| `estimated_duration` / `max_duration` | Advisory run-length estimates for the document's readers (humantime strings). Optional; parsed and validated, enforced by nothing. |
| `on_unsafe` | How the run reacts to `rp`'s unsafe transition: `pause` (the default), for a document whose frames need the sky, or `continue`, for one of darks, bias and panel flats. Optional ([Safety Behavior](#safety-behavior)). |
| `triggers` | Document-global reactive rules, evaluated alongside the procedure tree. |
| `root` | The procedure tree — conventionally a `sequence` container, though any instruction is structurally valid as the root. |

### Instructions

The v1 instruction vocabulary. Every instruction is a JSON object with
exactly one *discriminant* key (`tool`, `sequence`, `repeat`, `if`, `set`,
`try`, `fail`, `wait`, `log` — plus `script`, reserved but rejected in v1)
plus the optional common keys `id` (a string used in
logs and error messages) and `once` (see
[Re-entrancy Contract](#re-entrancy-contract)). Unknown keys are a
validation error — misspellings must not silently no-op.

#### `tool` — call an MCP tool

```jsonc
{ "tool": "capture",
  "args": { "camera_id": { "$expr": "params.camera_id" },
            "duration": "300s" },
  "retry": { "max_attempts": 3, "backoff": "10s" } }
```

- `args` values are **literal JSON by default**. A value that must be
  computed is wrapped as `{ "$expr": "<expression>" }`. This keeps literal
  strings (humantime durations, filter names) unambiguous and lets static
  validation type-check every literal argument against the tool's JSON
  Schema. `$expr` is recognized as a **direct** argument value, and as
  a member value of an object written literally as a direct argument
  (`focus_train`'s `center`: `{ "ra": { "$expr": "session.target_ra" },
  … }`), so a tool whose parameter is an object of computed fields can
  be called. A `$expr` key nested anywhere deeper, or inside an array,
  is a validation error — letting it pass as data would silently send
  the wrapper object to the tool, exactly the no-op misspelling the
  format forbids.
  A `$expr` result that is a whole number within f64's exact-integer
  range is serialized as a JSON **integer**: expression arithmetic
  always produces f64, while tool parameters are commonly
  integer-typed (a panel brightness, a camera gain), and a `127.0`
  would fail their deserialization where `127` succeeds. Fractional
  and out-of-range results pass through unchanged.
- A document names no train lease. The engine adds the run's lease id
  as `lease_id` to every call whose tool declares that parameter, and
  an `args` that names `lease_id` is a validation error
  ([The run's lease](#the-runs-lease)).
- The tool's structured result becomes `result` for the instructions that
  follow (see [`result` scoping](#result-scoping)).
- Optional `retry`: on tool error, retry up to `max_attempts` total attempts
  with a fixed `backoff` delay between attempts. Default: no retry.
- A tool error (after retries) raises a workflow error that propagates
  outward through enclosing `try` instructions (see `try`), ultimately
  failing the workflow.
- If the tool result carries a **correction** — a `pending_correction`
  object, or `status: "aborted"` / `"blocked_by_correction"` with a
  `correction` object — the engine fires the synthetic
  `correction_requested` trigger source (see
  [Triggers](#triggers)) with the correction as the event payload, then
  continues. An `aborted` tool result is **not** a workflow error — the
  document decides how to react via a trigger. `rp`'s built-in tools
  return no correction; `rp` relays a tool provider's result verbatim, so
  a provider's tool can return one.

#### `sequence` — ordered container

```jsonc
{ "sequence": [ /* instructions, executed in order */ ] }
```

There is deliberately no parallel container in v1: it would add
little, because device-level concurrency already lives inside `rp` tools
such as `capture`-while-guiding.

#### `repeat` — loop

```jsonc
{ "repeat": { "until": "abs(result.median_adu - session.target_adu) / session.target_adu <= 0.05",
              "max_iterations": 10 },
  "body": [ /* instructions */ ] }
```

- Exactly one of `until` (expression, checked **after** each pass), `while`
  (expression, checked **before** each pass), or `count` (integer or
  `$expr`) is required.
- `max_iterations` (integer or `$expr` — evaluated once at loop entry, and
  a workflow error unless it yields a positive integer) is **required**
  alongside `until`/`while` — unbounded loops are a validation error. When
  `max_iterations` is exhausted without the condition being met, the loop
  still *completes*, with `result.converged = false` (see
  [`result` scoping](#result-scoping)); the document
  decides whether that is fatal (an `if` + `fail` pattern) or a warning
  (`log`). This mirrors `calibrator-flats`' non-converged-exposure warning
  behavior.
- Bound evaluation pins: a `$expr` bound must yield an integer-valued
  number (`2.0` from a tool result counts; `2.5` or a string is a workflow
  error at loop entry); `count` may be zero (zero passes), `max_iterations`
  must be ≥ 1. A `while` condition is also evaluated once *after* the
  final permitted pass, so a condition that turns false exactly at the
  budget still completes with `result.converged = true` — `converged =
  false` means the budget ran out while the condition still requested
  another pass. On a `count` loop, `max_iterations` is a guard against a
  runaway `$expr` count: if the evaluated `count` exceeds it, the loop
  fails loudly at entry rather than silently truncating the pass count.

#### `if` — conditional

```jsonc
{ "if": "result.hfr > session.baseline_hfr * 1.2",
  "then": [ /* instructions */ ],
  "else": [ /* optional */ ] }
```

#### `set` — write the blackboard

```jsonc
{ "set": { "session.last_focus_hfr": "result.hfr",
           "session.target_adu": "result.max_adu * params.target_fraction" } }
```

- Keys must be `session.*` paths; values are always expressions.
- All values are evaluated before any key is written — a `set` cannot read
  its own writes. Because of this, keys within one `set` must not
  **overlap** (no key may be a path prefix of another, e.g. `session.a`
  alongside `session.a.b`) — the write order would be ambiguous;
  validation rejects the overlap.
- Writing a nested key creates missing (or `null` — the same thing, in
  `has()`'s view) intermediate objects; an intermediate that exists as a
  **non-object** (`session.a.b` when `session.a` is a number) is a
  workflow error — silently discarding the scalar would hide a document
  bug.
- `set` is the **only** way state crosses instruction boundaries or survives
  a crash. `result` is transient by design — anything worth keeping is
  copied to the blackboard explicitly, which makes the resume semantics
  visible in the document itself.
- Each `set` persists the blackboard atomically before the next instruction
  runs (see [Blackboard](#blackboard-and-persistence)).

#### `try` — cleanup and error handling

```jsonc
{ "try": [ /* body */ ],
  "catch": [ /* optional: runs on body error; error.* in scope */ ],
  "finally": [ /* optional: always runs */ ] }
```

- Semantics follow the `calibrator-flats` cleanup guard: `finally` runs
  whether the body succeeded, failed, or was cancelled by safety — with the
  caveat that after a safety cancellation `rp` has already secured the
  equipment and closed its safety gate, so `finally` instructions that
  call gated tools fail with the safety error; the engine runs them
  best-effort, logs each failure, and does not let a `finally` failure
  mask the original error.
- `catch` handles the error (the workflow continues after the `try`) unless
  it re-raises via `fail`. In `catch` and `finally` (on the error path),
  expressions can read `error.message`, `error.instruction_id`, and
  `error.tool` (null when the error was not a tool error).
  `error.instruction_id` is the raising instruction's **own** `id` (null
  when it declares none), not a nearest-ancestor id.
- `catch` answers only for the instructions of its own body. A trigger's
  action that runs at a safe point inside the body
  ([Triggers](#triggers)) is not one of them: an error the action leaves
  uncaught passes every `catch` around that safe point, the `finally`
  blocks run, and the session fails. The `catch` would otherwise report
  the trigger's failure as its body's and carry on from a state the
  trigger left half changed.
- `error.*` names the error the nearest enclosing error path is handling:
  a `catch` (or an error-path `finally`) binds it for its block and the
  enclosing scope's value is restored afterwards; a success-path `finally`
  leaves the enclosing scope's value visible (so a `finally` nested inside
  an outer `catch` still reads the outer error). Where no error is being
  handled, `error.*` reads as `null` — `has(error.message)` is the guard.
- `finally` failure semantics: on the success path a `finally` failure is
  a real workflow error; on the error path it is logged and the original
  error propagates (never masked), unless the failure is a trigger's,
  which takes the original error's place so that no outer `catch` hides
  it; a safety termination during `finally`
  supersedes everything. A safety termination also skips `catch` entirely
  — by then `rp` has secured the equipment and is refusing the run's
  gated calls, so there is nothing left to handle; only `finally` runs
  (best-effort).
- Triggers stay active while a `finally` runs, that of a run that is
  failing or being stopped included: their actions run at the safe points
  between its instructions ([Triggers](#triggers)). A `finally` ends at
  its first uncaught failure, and a trigger's passes the `try` around the
  step it came at, so a trigger that fails there leaves every later step
  undone, even where each step has a `try` of its own: a `finally` that
  stops the guider, parks and warms the camera stops after the first of
  them when a `guide_stopped` trigger fails. A document whose `finally`
  has steps that must all run keeps its triggers from failing there. The
  trigger wraps its body in `try`, or its `while` gate reads a flag that
  the `finally`'s first instruction sets and the start of the root
  clears, since a run paused during its `finally` re-executes from the
  root with the flag still set.

#### `fail` — raise a workflow error

```jsonc
{ "fail": { "message": "'exposure never converged'" } }
```

Accepted anywhere an instruction is (`catch`, `then`, `else`, a `repeat`
body, …) and raises a workflow error deliberately; inside `catch` it
re-raises, propagating the failure outward. `message` is an expression —
quote it (as above) for a fixed string. A non-string message value is
rendered as compact JSON (an error message is terminal output, not data).

#### `wait` — pause at a safe point

```jsonc
{ "wait": { "duration": "30s" } }
{ "wait": { "duration": { "$expr": "params.no_target_wait" } } }
{ "wait": { "until_event": "guide_settled", "timeout": "5m" } }
{ "wait": { "until": "seconds_until(session.flip_at) <= 0", "poll_interval": "10s", "timeout": "2h" } }
```

- Exactly one of `duration`, `until_event` (an `rp` event name), or `until`
  (expression re-evaluated every `poll_interval`, default `"10s"`).
- `duration` is a duration string, or an `{"$expr": …}` wrapper evaluated
  once as the wait begins, which must yield one: a `duration` parameter,
  which expressions read as its humantime string, lets a run set how long
  its document pauses. The value is held to a literal's format, so one
  that is not a duration string, or is longer than 24 hours, raises a
  workflow error at the wait. A `timeout` and a `poll_interval` are
  literals.
- `until_event` and `until` require a `timeout`; expiry raises a workflow
  error. Triggers keep firing during a `wait` — a `wait` is one long safe
  point.
- An `until` condition is evaluated on entry, after each `poll_interval`,
  and one final time exactly when the timeout expires (the last sleep is
  clamped to the remaining budget) — only then does expiry raise. The
  timeout budget is measured by accumulated sleep time (monotonic), so a
  wall-clock adjustment (NTP step) can neither fire a timeout early nor
  extend a wait; the wall clock feeds only `seconds_until()`, where
  calendar time is the point.
- An `until_event` wait matches against every event received since the
  **run** started, not just those arriving after the wait began: the
  engine's event intake opens before the first instruction and buffers
  while instructions run, so an event emitted during an earlier
  instruction (say, the `exposure_complete` of a capture the document
  just made) still satisfies a later wait. Buffered events are checked
  once more exactly when the timeout expires — only then does expiry
  raise (the same final-evaluation rule as `until`). Its budget is
  measured like `until`'s: monotonic time spent waiting, so trigger
  actions running during the wait do not count against it. Every
  consumed event — the matching one included — feeds trigger
  evaluation; the wait neither extends nor aborts for non-matching
  ones. If the event stream is down, the
  wait simply runs to its timeout — a missing stream is never an
  instruction error ([Event Subscription](#event-subscription)).

#### `log` — operator-visible message

```jsonc
{ "log": { "level": "info",
           "message": "exposure converged",
           "values": { "duration": "session.duration" } } }
```

`level` is `debug` (default), `info` or `warn`, matching the workspace
logging rule (`info` only where the operator derives clear value, `warn`
for a failure the run goes on from that the operator should look into).
`values` entries are expressions, rendered into the structured log
record.

#### Reserved: `script`

`{ "script": … }` is **reserved** for a future sandboxed Luau handler
node. v1 validation rejects it with an explicit "reserved for a future
format version" error rather than "unknown key", so
documents written against a future version fail comprehensibly on an old
engine.

### `result` scoping

`result` is always the structured result of the most recently completed
result-producing instruction on the current execution path. Concretely:

- `tool` calls produce their structured result. A completed `repeat`
  produces a loop summary — `result.iterations`, plus `result.converged`
  for `until`/`while` loops (`true` when the condition was met, `false`
  when `max_iterations` ran out).
- `set`, `log`, and `wait` produce no result and leave `result` unchanged;
  containers (`sequence`, `if`, `try`) leave whatever the last instruction
  executed inside them left. In particular, the first instruction of a
  `then`/`else`/`catch`/`finally` block sees the `result` that was in
  scope when the branch was taken — an `if` condition reads `result`
  without consuming it.
- A `repeat`'s `until` expression is evaluated with the `result` left by
  the pass that just completed; `while` is evaluated with the `result` in
  scope before the upcoming pass.
- `result` is `null` at the start of a session and at the start of a
  trigger `do` block.

### Triggers

Triggers are the reactive overlay: cross-cutting rules that fire while the
procedure tree runs. They are declared at the document top level.

```jsonc
{
  "id": "refocus-on-hfr-degradation",
  "on": { "event": "frame_measured" },
  "when": "event.train_id == params.train_id && event.frame_type == 'Light' && event.hfr != null && has(session.baseline_hfr) && session.baseline_frame == event.frame && event.hfr > session.baseline_hfr * 1.2",
  "while": "session.imaging == true",
  "cooldown": "15m",
  "do": [
    { "tool": "focus_train", "args": { /* … */ } },
    { "set": { "session.baseline_hfr": "null" } }
  ]
}
```

(`frame_measured` is the event `rp` emits once it has measured a frame
whose `capture` asked for it: the frame's `document_id`, the `train_id`
of the train the camera ends and the capture's `frame_type`, as on
`exposure_complete`, the frame's HFR, and `frame`, what the frame was
taken as — its target, filter, binning, readout mode, exposure and focuser position
(`rp.md` § Capture Tool Details, Measuring the frame). The `when` gate
takes the imaging train's light frames alone, since a focus sweep's, a
centring solve's and the guide camera's frames are untyped, and holds a
frame only against a baseline another rule recorded from a frame taken
as the same `frame`; the focus clears it, so the next light frame is
recorded as the new one. With the comparison in `when`, `cooldown`
bounds how often the rule refocuses, and every frame is compared.)

| Field | Meaning |
|-------|---------|
| `id` | Required, unique within the document. Names the trigger in logs and in the `session._triggers.*` bookkeeping state. |
| `on` | The source. `{ "event": "<rp event name>" }` — an envelope from the SSE stream; the envelope's `payload` becomes `event.*`. `{ "poll": { "tool": "<name>", "args": { … }, "interval": "30s" } }` — the engine calls the tool on the interval and the result becomes `event.*`. `{ "event": "correction_requested" }` — the synthetic source fired when a tool result carries a correction (payload: `event.action`, `event.reason`, `event.source`, plus engine-synthesized `event.delivery` — `"immediate"` when the tool result was `aborted`, `"after_current"` for `pending_correction`). |
| `when` | Optional expression over `event.*` + the usual namespaces. The trigger fires only when it evaluates to `true`. Absent = always fire. |
| `while` | Optional expression gate evaluated at fire time; lets a document scope a trigger to a phase via a blackboard flag (e.g. set `session.imaging = true` when the capture loop starts). This is the v1 substitute for container-scoped triggers, which are deferred. |
| `cooldown` | Optional minimum interval between firings (humantime). Last-fired timestamps live in the blackboard, so cooldowns survive resume. |
| `once` | Optional boolean: fire at most once per session (recorded in the blackboard). |
| `do` | Instructions, same vocabulary as the tree (nested triggers excepted). |

**Interleaving contract (safe points).** Trigger `do` blocks never preempt
an in-flight instruction. When a trigger fires, its action is queued; queued
actions run at the next **safe point** — after the current instruction
completes, or continuously during a `wait`. Multiple queued triggers run in
document order. A trigger whose action is queued or running does not queue
again. Only `rp` (safety) and Sentinel (watchdog) ever abort an in-flight
operation: a document cannot cut one short, not even through a trigger
on a *correction* in a tool result (`correction_requested`), whose
action waits for the next safe point too. `rp`'s built-in tools return
no correction; a tool provider's result, relayed verbatim, can carry
one.

**Poll lifecycle.** Poll triggers start when the workflow starts and stop
when it completes or is cancelled. A poll whose tool call fails logs at
`debug!` and skips that cycle — a flaky poll must not kill the session.

Implementation pins (`src/engine/`):

- **The pump.** Trigger evaluation is single-threaded and runs only at
  safe points: drain buffered events (synthetic first, then the SSE
  intake), match and gate them against each trigger, call due poll
  sources, then run queued actions in document order. An event that
  arrives mid-instruction waits in the intake until the instruction
  completes. The run's last safe point follows its last instruction: an
  event still in flight on the stream when the tree completes does not
  fire its trigger — a document that must react to its final operation's
  events ends with a short `wait`. Trigger evaluation never re-enters:
  inside a trigger action
  the pump only moves intake events into the engine's pending buffer
  (an `until_event` inside a `do` block matches against that buffer
  without feeding evaluation), and anything a trigger action itself
  provokes — new events, a synthetic correction from one of its tool
  calls — is evaluated at the next safe point on the procedure tree.
- **Occurrence counters.** Because the pump consumes events for trigger
  evaluation, the engine keeps a per-event-name count of *unconsumed
  occurrences* (names and counts only — no event history). An
  `until_event` wait is satisfied by, and decrements, one unconsumed
  occurrence of its event name — that is how "matches every event since
  the run started" (§ `wait`) survives trigger evaluation running
  first. A wait consumes only its own event name's occurrences: other
  names' events remain for later waits, and have already fed
  evaluation.
- **Gate timing.** `when` (together with the `once`, `cooldown`, and
  already-queued checks) is evaluated when the event is drained — a
  passing trigger queues its firing with the event payload. `while` is
  evaluated at fire time, immediately before the action runs, so an
  earlier trigger's action in the same batch can retract a later one by
  flipping the phase flag. An expression error or non-boolean value in
  either gate is a workflow error: a gate that cannot be evaluated is an
  authoring bug, and silently never-firing would hide it (write robust
  gates with `has()` and `??`).
- **Errors in actions.** An uncaught workflow error inside a `do` block
  fails the session, its message prefixed with the trigger id, wherever
  on the tree the safe point lies: no `catch` around it handles the
  error, and the `finally` blocks around it run. An error in a `when` or
  `while` gate does the same. A trigger that must not take the session
  down wraps its body in `try`. One that fails while a `finally` runs
  cuts that `finally` short (§ `try`). A safety
  termination during an action behaves as § Safety Behavior.
- **Bookkeeping.** `session._triggers.<id>.last_fired` (RFC 3339 wall
  time) and `.fired_once` are recorded when the action **completes
  successfully** — mirroring instruction `once` semantics, an action
  interrupted by a crash or termination does not count as fired, and
  instruction-level `once` markers inside the `do` block are the tool
  for non-repeatable steps within it. Cooldowns compare wall-clock time
  (they must survive resume, so they cannot use the monotonic reading
  that measures `wait` budgets); a backwards clock step extends a
  cooldown rather than firing early.
- **Polls.** The first cycle of a poll source is due one `interval`
  after the run starts, and each handled due reschedules the next at
  now + `interval` (missed cycles collapse — no burst after a long
  instruction). The schedule is in-memory: on a resume
  polls restart with a fresh first-due. A due poll whose trigger cannot
  fire anyway (`once` spent, cooldown open, firing already queued)
  skips the tool call entirely. An argument-expression failure counts
  as a call failure (`debug!`, skip the cycle) — poll args commonly
  read session state a later phase sets, and a poll must not kill the
  session before that phase arrives. During waits, sleep segments are
  clamped to the next poll due so polls stay on schedule; between
  instructions a due poll runs at the next safe point. A zero
  `interval` is a validation error.
- **Synthetic corrections.** A tool result with `status: "aborted"` or
  `status: "blocked_by_correction"` carrying a `correction` object
  synthesizes `correction_requested` with `event.delivery =
  "immediate"`; a result carrying `pending_correction` synthesizes it
  with `"after_current"`. The synthetic event is
  evaluated at the safe point immediately after the carrying tool call,
  ahead of that safe point's intake drain. A correction value that is
  not a JSON object is logged at `debug!` and ignored.
- **Action scoping.** A `do` block starts with `result = null` and
  `error.*` null and sees the firing's payload as `event.*`; all three
  are restored when the action ends (§ `result` scoping).
- **Waits.** A wait is one long safe point: the pump runs continuously
  between sleep segments, and time spent in trigger actions never
  counts against a wait's duration or timeout budget (budgets measure
  monotonic time around the sleeps alone). The awaited event of an
  `until_event` also feeds trigger evaluation — a trigger on the same
  event still fires, during the wait's own safe point, before the wait
  returns. An `until` condition may be re-evaluated more often than
  `poll_interval` while trigger actions run; `poll_interval` is the
  guaranteed maximum gap between evaluations only while idle.

### Expressions

Expressions are strings in a small, pure, CEL-style language. They appear in
`when` / `while` / `until` / `if` / `set` values / `$expr` wrappers /
`fail.message` / `log.values`.

**Namespaces** (read-only except via `set`):

| Namespace | Contents | Lifetime |
|-----------|----------|----------|
| `params.*` | Run parameters after defaulting/type-check; on a resume the engine also injects `params._recovery.*` ([Re-entrancy Contract](#re-entrancy-contract)). | Session (immutable). |
| `session.*` | The blackboard. | Session (persisted, survives crash/resume). |
| `result.*` | Structured result of the most recent result-producing instruction ([`result` scoping](#result-scoping)). | Until the next result-producing instruction. |
| `event.*` | The triggering envelope payload (in trigger `when`/`do`) or poll result. | One trigger firing. |
| `error.*` | `message`, `instruction_id`, `tool` inside `catch`/`finally`. | One error scope. |

`event.*` is only in scope in a trigger's `when` / `while` / `do`;
`error.*` only inside `catch` / `finally` blocks. Referencing either
anywhere else is a **load-time validation error** (the engine knows
statically the value could never be non-null there), pointing at the
offending namespace root within the expression.

**Semantics:**

- Types: `null`, boolean, number (f64), string, plus JSON arrays/objects
  from tool results (member access and indexing only).
- Operators: `== != < <= > >=`, `+ - * / %`, `&& || !`, `?:` (conditional),
  parentheses.
- Functions (v1): `abs`, `min`, `max`, `clamp(x, lo, hi)`, `floor`, `ceil`,
  `round`, `seconds("1m30s")` (humantime string → f64 seconds),
  `humantime(secs)` (f64 seconds → humantime string, for building tool
  args), `has(session.x)` (path exists and is non-null),
  `seconds_until("<RFC3339>")` (evaluated against the engine's clock at
  evaluation time — the one sanctioned exception to tenet 4's purity rule,
  needed for dawn/flip math).
- **No** loops, user function definitions, assignment, tool calls, string
  interpolation, or regular expressions. Anything effectful is an
  instruction; anything algorithmic beyond this belongs in a built-in `rp`
  tool or (future) a `script` node.
- Accessing a missing path yields `null`; `null` in arithmetic or comparison
  (other than `==`/`!=`) raises an expression error → workflow error at
  that instruction. Authors guard with `has()` / `!= null` (as the trigger
  example above does). This is deliberate: silent `null` propagation in a
  system that moves telescopes is worse than a loud 2 a.m. error.
- Division or remainder by zero raises. There is no implicit type
  coercion.
- **A threshold on a difference or product of decimals compares
  rounded values.** Arithmetic on f64 decimals carries binary residue:
  `1.3 - 2.3` has a magnitude of `0.9999999999999998`, and
  `5000 * 1.13` computes as `5649.999999999999`. A bare
  `abs(a - b) >= delta` therefore misses a difference of exactly
  `delta`, and a value exactly on a computed bound falls on either side
  of it. A document that holds such a quantity against a threshold
  scales both sides to a whole unit far below the quantity's
  resolution and rounds them, e.g.
  `round(abs(a - b) * 1000) >= round(delta * 1000)`. The shipped
  documents do this for temperatures (millidegrees) and ADU (milli-ADU).

**Grammar pins:**

- **Number literals use JSON number syntax, unsigned** (`-` is the unary
  operator): a leading digit is required (`0.5`, not `.5`), digits must
  follow the decimal point (`5.0`, not `5.`), exponents are allowed
  (`1.5e-3`), and leading zeros, hex/octal/binary forms, `_` separators,
  and bigint suffixes are rejected. A literal that overflows f64 is a
  parse error.
- **Strings** are `'…'` or `"…"` (single quotes are the ergonomic choice
  inside JSON documents) with exactly the escapes
  `\\ \' \" \n \r \t \uXXXX`; raw newlines and any other escape are
  errors.
- **Identifiers** (namespace roots and `.`-fields) are ASCII
  `[A-Za-z_][A-Za-z0-9_]*`. `null` / `true` / `false` are reserved words
  and cannot be field names — use `['null']` indexing for such keys.
  Other keys (unicode, `$`, spaces) are reachable the same way.
- **Comparison and equality operators form one non-chaining precedence
  level**: `a < b < c` and `a == b < c` are parse errors ("comparison
  operators cannot be chained"); parenthesize explicitly. Rationale: CEL
  groups `a == b < c` as `(a == b) < c` while JavaScript groups it as
  `a == (b < c)` — the format refuses the ambiguity instead of inheriting
  either convention.
- **Precedence** (tightest first): postfix (`.` `[]` call) → unary
  (`!`, `-`) → `* / %` → `+ -` → comparisons (non-chaining) → `&&` →
  `||` → `?:` (right-associative).
- **No comments**, no unary `+`, no `--`/`++` (write `-(-x)` for double
  negation), no trailing commas in argument lists, and calls only on bare
  built-in function names (no method-call syntax).
- `min` / `max` take two or more arguments; every other function's arity
  is fixed at its signature.
- **Nesting depth is capped at 64 levels** (parentheses, unary runs,
  argument lists, ternary branches). No legitimate expression comes near
  this; without the cap, adversarially deep input overflows the parser
  stack.

**Evaluation pins:**

- **Path traversal is total** — it never raises. Member/index access
  through `null`, a missing key, an out-of-range / negative / non-integer
  array index, a non-string object key, or a value of the wrong shape
  yields `null`. `has(path)` is true iff the path resolves to non-null
  (an explicit JSON `null` value counts as absent). The loudness comes
  when the `null` reaches an operator or function, per the null rule
  above.
- **Arithmetic and ordered comparisons are numbers-only.** `+` does not
  concatenate strings; `< <= > >=` on strings is a type error (string
  ordering is deliberately undefined — `==` / `!=` are the string
  comparisons).
- **Runtime overflow raises at the producing operation**: any `+ - * / %`
  result outside the finite f64 range is an evaluation error there (not
  at `set` persistence). Together with finite literals, JSON-sourced
  values, and the division/remainder-by-zero rule this makes ±Infinity
  and NaN unrepresentable — every number in the system is finite.
- **No truthiness.** `&&` / `||` / `!` and the `?:` condition require
  booleans. `&&` / `||` short-circuit left to right and `?:` evaluates
  only the taken branch — this is what makes
  `has(session.x) && session.x > 0` a sound guard.
- **Equality is deep and total.** `==` / `!=` accept any two values:
  structural for arrays/objects, numbers by numeric value regardless of
  JSON representation (a tool result's integer `5` equals the literal
  `5`), cross-type comparison is `false`, never an error.
- `%` is the f64 remainder (sign follows the dividend); `round()` rounds
  half away from zero; `clamp(x, lo, hi)` raises if `lo > hi`;
  `humantime(n)` requires a non-negative in-range number;
  `seconds_until(s)` requires an RFC 3339 string and is measured against
  the engine clock injected into the evaluation context (never the wall
  clock directly), so evaluation stays deterministic and testable. It
  also reads the ISO 8601 forms jiff's parser takes beyond RFC 3339
  (seconds left off, an hour-only offset, a `[zone]` annotation, the
  basic `20260703T040500Z`), each as the instant it names.

The implementation (`src/expr/`) is a **hand-rolled lexer + Pratt parser
with a hand-written evaluator** — the parser is dependency-free; the
evaluator sits on the workspace's `serde_json` (values), `humantime`
(`seconds`/`humantime`), and `jiff` (`seconds_until`). A parser crate
does not replace it: the `cel` crate's parser (0.14) collapses a run of
identical unary operators into one (`- -x` → `-x`, a silent sign flip)
and its AST has no parenthesis nodes, so the non-chaining comparison
rule cannot be checked; an `oxc_parser` (0.138) JS-expression subset
enforces the pins above only behind wrapper lexical checks that
duplicate the hand lexer, on top of 73 dependencies
([the comparison of the three parsers](../plans/archive/workflow-dsl.md)).
The conformance corpus (`src/expr/conformance_tests.rs`) is the module's
suite, alongside proptest round-trip/no-panic properties and a cargo-fuzz target
(`services/session-runner/fuzz/`, standalone workspace, run with
`cargo +nightly fuzz run expr_parse`). Parse-time errors (lexing,
parsing, static checks: namespace roots, known functions and arities,
`has()` path arguments) and evaluation errors share one serializable
error type carrying a byte span into the expression source, for mapping
to JSON-Pointer locations in `/validate` responses.

## Blackboard and Persistence

The blackboard (`session.*`) is the workflow's only mutable state. It is a
JSON object persisted to `<state_dir>/<session_id>.json` with the workspace
atomic-write pattern (sibling temp file, fsync, rename, fsync parent
directory — same as `rp`'s exposure documents). The rename replaces the
file even while another process holds it open for reading (on Windows,
a POSIX-semantics rename), and that reader keeps the document it opened;
on Windows a reader that opened the file without delete sharing still
refuses the replace, and the write fails.

Writes happen after **every** mutation: each `set`, each `once` completion
marker, each trigger bookkeeping update (cooldown timestamps, once flags).
Mutations are small and infrequent (human-scale session cadence), so write
amplification is a non-issue; the invariant "the file always reflects every
completed `set`" is what makes tenet 2 sound.

Engine bookkeeping lives under reserved keys the schema forbids documents
from setting directly: `session._once.*` (completed once-markers),
`session._triggers.<id>.*` (`last_fired` RFC 3339 timestamp, `fired_once`
flag — § Triggers implementation pins).

The file is deleted when a run ends — complete, failed, or stopped; a
leftover file under a **new** run's session id is deleted **eagerly** at
`POST /runs`, before the run starts — lazy replacement on first persist
would not be enough, because a pause before the first write must not
leave a stale file (stale `_once` markers included) to be mistaken for
this session's state on resume.

Next to the blackboard lives the **run manifest**,
`<state_dir>/<session_id>.run.json` — `run_id`, `session_id`, `workflow`,
the raw `params`, `started_at`, and for a run started outside a night
its own lease's `lease_id` (§ Runs → The run's lease) — the record a
restarted `session-runner` resumes from (§ Runs → Self-resume on
startup). It is written (with the
same atomic-write pattern) before the first instruction runs and, when
the run ends, unlinked **before** the blackboard: the manifest is the one
marker self-resume acts on, so a crash between the two unlinks leaves an
orphan blackboard — replaced eagerly by the next run under that session
id — never an ended run that a restart would execute again.

## Re-entrancy Contract

Resume is re-execution: on a resume, the engine reloads the
blackboard and runs the document from the root. For this to continue the
session rather than repeat it, documents must be **re-entrant**:

> Running the document from the top with the persisted blackboard and the
> current device state must converge to *continuing* the session, not
> redoing completed work.

The format provides three tools for this, in preference order:

1. **Dispatch-driven loops.** A capture loop that asks `get_next_target`
   before every frame is naturally re-entrant —
   the frames `capture` already wrote *are* the resume state, since
   `rp` derives progress from them on every read (rp.md § Progress
   derivation). This is the ecosystem lesson (Ekos counts frames on
   disk; Target Scheduler keeps a DB) applied through `rp`'s planner.
2. **Idempotent procedure.** Startup steps that are safe to repeat (cool
   the camera to a setpoint, unpark, connect) simply re-run.
3. **`once` markers** for steps that are *not* safe or sensible to repeat:

   ```jsonc
   { "tool": "calibrator_on", "args": { "calibrator_id": "flat-panel" },
     "once": "panel-on" }
   ```

   When the instruction completes **successfully**, `session._once["panel-on"]`
   is recorded (a failed instruction re-runs on resume); on re-execution
   the instruction is skipped. A skipped instruction produces nothing and
   leaves `result` unchanged — a following instruction that reads `result`
   must not assume the marked instruction just ran (that assumption is
   itself a re-entrancy bug). `once` keys must be unique
   within a document (validated). Use sparingly — a document that needs many
   `once` markers is usually missing a dispatch loop.

Resume behavior — on every in-process resume (a safety pause lifting,
`rp` back after an outage, a `session-runner` restart; § Runs):

1. Confirm safe conditions (`get_safety_status`) — a resume never
   re-executes into a closed gate — on the pass's event stream, already
   subscribed, so a transition after the read reaches the re-executed
   document (§ Safety Behavior).
2. Hold the run's lease ([The run's lease](#the-runs-lease)): renew it, and take it again with a fresh id when `rp`
   reads it not held. The unsafe transition ended it, an `rp` restart
   forgot it, and a `session-runner` restart finds it live until its
   idle window has passed. A lease `rp` reads `released`, or a
   re-acquire it refuses, ends the run as `failed` instead.
3. Reload the blackboard for `session_id`. A missing blackboard file is not
   an error — the document starts with an empty `session.*` (first-run
   equivalent), because a crash can predate the first `set`.
4. Re-validate the document against the live tool catalog (equipment may
   have changed across the outage).
5. Log the reason at `info!` and expose it as `params._recovery.reason`
   — `"safety_interruption"`, `"rp_outage"`, or `"engine_restart"` — so a
   document *may* branch on it (e.g. re-run `center_on_target` after any
   interruption) — but a correct document does not need to.
6. Execute from the root.

## Safety Behavior

On an unsafe transition `rp` — not `session-runner` — cancels the run's
in-flight *gated* tool call (a `slew` aborts its motion, a `capture` of
a frame that needs the sky aborts its exposure, and either answers the
tool error `cancelled: safety`), stops guiding, parks the mount, closes
every cover, ends every train lease, the run's among them, and answers
the run's further
gated calls with the `SafetyUnsafe` JSON-RPC error while conditions stay
unsafe. A `capture` of a frame that needs
the sky is gated for its call: a `Light`, and a `Flat` or an untyped
capture that names no panel as its `light_source` (per `rp.md`
§ Safety and § Capture Tool Details). Ungated calls — reads, `park`,
`close_cover`, a dark-frame or panel-flat `capture` — keep answering,
and one in flight runs to its end. The transition ends the run's lease,
and the run takes it again at its next call
([The run's lease](#the-runs-lease)).

There is no MCP session to terminate — the transport is session-less —
so `rp` notifies the run instead, and the engine passes the transition
to it whether or not a call of its failed: the `safety_changed` event
on the stream, and, should the stream miss it, the run's next call or
lease renewal, which `rp` refuses with the lease `ended at the unsafe
transition`. The engine renews every minute through a `wait`, so a run
that makes no call during a spell learns of it too, even once the roof
reads safe again: the mount is parked and the covers closed either way.
The document's `on_unsafe` decides what the transition means for the
run:

- **`pause`**, the default, for a document whose frames need the sky:
  the run takes the engine's **safety pause** at its next safe point,
  a `wait` cut short. Such a run never starts while conditions read
  unsafe either: it waits for safe ones before its first instruction,
  as a resume does.
- **`continue`**, for a document of darks, bias and panel flats: the
  run carries on through the spell and can finish.

A pass subscribes to the event stream before its read of safe
conditions and runs the document on that subscription, so a
`safety_changed` that comes after the read reaches the pass, whatever
lease it works under, or none: one that comes before the first
instruction pauses a `pause` run at its first safe point. The events
the read waits through, during a spell, are not the pass's.

Under either, an in-flight call that fails with `cancelled: safety`, or
a gated call or sky capture refused with the safety error, is a safety
pause as well, so a `continue` run that reaches work that needs the sky
pauses there.

The engine's error posture is three-way, pinned in the MCP client's
error mapping:

| The call… | Engine error | Posture |
|-----------|--------------|---------|
| returns with the MCP `is_error` flag, or with a result violating the one-JSON-text-block convention, or is answered with the JSON-RPC internal error (`-32603`) | `Failed` | a **workflow error** — retryable per the instruction's `retry`, catchable by `try` |
| is cancelled for safety (the exact text `cancelled: safety`) or refused while unsafe (`SafetyUnsafe`, `McpCallError::SafetyStopped`) | `SafetyStopped` | a **safety pause** — never retried, never caught |
| fails at the request level — transport loss, or a JSON-RPC error that is neither the internal error nor the safety refusal (`rp` restarting, the network) | `Unavailable` | an **`rp` outage** — never retried in place, never caught |
| is refused because the run's lease is not held (a tool error containing `lease '<lease_id>' is not held: <why>`) | `LeaseLost` | never retried in place, and by the why: when the unsafe transition ended the lease, an `rp` restart forgot it, or it ended idle because its renewals could not reach `rp` for its whole window, the run takes the lease again with a fresh id. A call `rp` refused itself is then sent again under the new id, so an ungated call, a dark or a panel flat, goes on, and a gated one meets the safety gate as any does. A call whose refusal came from inside it, a provider tool's or `center_on_target`'s that ran part of its work, is a **workflow error** carrying the refusal, retryable per the instruction's `retry` and catchable by `try`. When the lease was released, or the re-acquire is refused, it is the **end of the run**, `failed` with the refusal as its error, never caught, `finally` blocks run best-effort |

A call `rp` refused itself is one whose error leads with its own tool's
name: `rp` leads its refusal of a call's lease with the tool the call
named (`capture: lease '<lease_id>' is not held: …`). A provider tool
that relays `rp`'s refusal of one of its own calls carries that inner
call's tool instead (`move_focuser: lease …` inside a `focus_train`
error), and so does `center_on_target` for one of its captures: the
call ran, and sending it again would repeat what it had done. The
document decides whether to run it again. A call refused because
another workflow's lease holds its device (a tool error containing
`is held by lease <handle> (<holder>)`) is an ordinary `Failed`: a
workflow error, retryable and catchable.

`rp` reports ordinary tool failures via `is_error` results. The
JSON-RPC internal error is a tool failure too: it is the answer to a
call whose handler panicked, in `rp` or in a tool provider whose answer
`rp` relays, and `rp` itself is up. An outage pause would reconnect at
once and re-execute the document from the root into the same panic, with
no end: `rp_outage_grace` bounds only the time `rp` stays away. Any other
protocol error means `rp` itself is unhealthy. Tool results arrive as
one JSON text content block: no content is a `null` result; anything
else — non-JSON text, a non-text block, or multiple blocks — is a loud
tool failure rather than a silently dropped or stringified result.

On a safety pause the engine:

1. Stops trigger evaluation and abandons queued trigger actions.
2. Unwinds the procedure tree **without running `finally` blocks** —
   the run is paused, not over. `rp` has already secured the equipment,
   and a `finally` that warmed the camera or opened the cover on every
   passing cloud would thermal-cycle the sensor and expose the optics
   for nothing; the blocks run when the run really ends. A spell long
   enough to be worth a warm-up ends a night's session, after its grace
   ([Sessions](#sessions)).
3. Keeps the blackboard (already current, by the write-on-mutation
   invariant) and the run manifest.
4. Waits, in-process, for safe conditions: `get_safety_status` every
   `safety_poll_interval`, woken early by a `safety_changed` event with
   `new_state: "safe"` on the SSE stream. `GET /runs/{id}` reports
   `state: "paused"`, `paused_reason: "safety"` meanwhile.
5. Resumes through the [re-entrancy contract](#re-entrancy-contract):
   takes the run's lease again, which the unsafe transition ended,
   reloads the blackboard, re-validates the document against the live
   catalog, sets `params._recovery.reason = "safety_interruption"`, and
   re-executes from the root.

An `rp` outage takes the same path with two differences: the wait is a
reconnect loop — backing off from 1 s to 30 s between attempts —
bounded by `rp_outage_grace` (default 10 m), after which the run
**fails** with the last connection error (its blackboard deleted like
any failed run's); and the resume reason is `"rp_outage"`. A
reconnected `rp` is checked for safe conditions before the run
re-executes, so an outage that ends unsafe simply becomes a safety
pause, and the run's lease is renewed, or taken again when a restart of
`rp` forgot it. `GET /runs/{id}` reports `paused_reason: "rp_outage"` during the
wait.

Both waits happen in this process: `rp` keeps no session registry and
never starts or restarts a run. A `POST /runs/{id}/stop` during
either wait ends the run at once as `stopped`, without `finally`
blocks — `rp` secured the equipment on the unsafe transition, and
during an outage there is nothing to talk to.

A document cannot subscribe to `safety_changed` to *countermand* any of
this; it may subscribe to it (e.g. to `log`), but by the time the trigger
would run, `rp` is refusing the run's calls. A document chooses its
reaction with `on_unsafe`, and pausing and resuming stay the engine's.

## Event Subscription

The engine consumes `rp`'s SSE stream (`/api/events/subscribe`) for trigger
sources and `until_event` waits. The SSE `id` is the envelope's `event_seq`;
on reconnect the engine
sends `Last-Event-ID`, and replay is exact within `rp`'s retention window
(the most recent 512 envelopes — `rp.md` § Real-Time Stream). If the engine
was gone long enough that its cursor was evicted, or its cursor predates a
restart of `rp` (then every retained envelope is replayed), the stream leads
with a `stream_gap` event: the engine logs the gap at `info!` and simply
continues — poll triggers re-observe current state on their next cycle, and
the re-entrancy contract already assumes events can be missed across an
outage. Events that arrive while no trigger matches
are discarded — the engine keeps no event history, only the per-name
unconsumed-occurrence counters that serve `until_event` waits
(§ Triggers implementation pins). The stream URL is derived
from the configured `mcp_server_url` origin unless overridden in
configuration.

Implementation pins (`src/events.rs`):

- The subscription is **per execution pass**: the initial connect
  completes inline on the start path (`POST /runs`, a resume), before
  the pass's read of safe conditions when it makes one, and so before
  its first instruction executes — an event emitted milliseconds into the
  first tool call is already being captured (the `until_event` buffering
  and trigger evaluation depend on this), and so is a `safety_changed`
  emitted after the read (§ Safety Behavior). The read's wait for safe
  conditions consumes the events it waits through; those after its last
  read are the pass's. A failed or timed-out first
  attempt does not block the session; it just falls through to the retry
  loop. Every subscribe attempt — initial and reconnect alike — is
  capped at 5 s end to end (TCP, TLS, response headers), so an endpoint
  that accepts the connection but never answers cannot hang the
  run's start or wedge the reconnect loop; reads of the established
  stream stay uncapped (an idle stream is healthy — `rp` keep-alives
  every 15 s). The subscription closes when the run
  ends. Reconnects after a dropped stream or refused connect retry every
  1 s, indefinitely, carrying the cursor; a session with a dead stream
  keeps running — tool calls, not events, decide whether `rp` is alive
  (§ Safety Behavior). The cursor is there from the first connect on:
  `rp` sends it, an `id:` alone, ahead of the live tail (`rp.md`
  § Real-Time Stream), so a stream that drops before its first event
  reconnects with it and is replayed what it missed. Only a first connect
  that never succeeds leaves the pass with no cursor.
- What the engine sees of an envelope is its event-type name plus its
  `payload` (the `event.*` value). Stream-control frames (`stream_gap`,
  `stream_error`, the cursor) and malformed frames never reach the engine.
- The intake buffers up to 256 events (matching `rp`'s own broadcast
  buffer) while an instruction runs; if the engine falls further behind,
  backpressure reaches the socket and `rp`'s slow-consumer cutoff +
  reconnect replay take over — the designed loss path, ending in a
  logged `stream_gap` at worst.
- The transport is the workspace's house SSE-client pattern (`sentinel`'s
  watchdog, `bdd-infra`'s harness client): a chunked `reqwest` `GET` and
  a hand-rolled `id:`/`event:`/`data:` parser.

Webhook delivery is not used: `session-runner` registers no event plugin
and never blocks `rp`'s tool pipeline. It is
purely a *consumer* of the stream plus an MCP *client*.

## Runs

A run is one execution of one document, started by whoever has the
authority to start it — an operator, `ui-htmx`, a scheduler — and owned
end to end by `session-runner`: it starts, pauses, resumes, and ends in
this process, and its outcome is read back here. `rp` is the run's tool
server, nothing more.

### `POST /runs`

```jsonc
// request
{
  "workflow": "deep_sky",             // <name>.json in workflows_dir, or an absolute path
  "params": { "train_id": "main" },   // validated against the document's declarations
  "session_id": "2026-09-03-night"    // optional; names the blackboard file
}
// 202 Accepted
{ "run_id": "run-6f1c0e2a…", "session_id": "2026-09-03-night" }
```

- `workflow` names a document: `<name>.json` resolved in the configured
  `workflows_dir` (the `.json` suffix may be spelled out; it is appended
  when absent), or an absolute path. Resolution outside `workflows_dir`
  for relative names is rejected.
- `params` is validated against the document's `parameters` declarations
  (unknown parameter names are errors; missing required parameters are
  errors; types must match). Absent means `{}`.
- `session_id` names the blackboard (`<state_dir>/<session_id>.json`) and
  the run manifest; it must be a single path component. Absent, one is
  minted (`session-<UTC timestamp>-<suffix>`). A leftover blackboard under
  that id is deleted eagerly. `run_id` is minted per run and is what the
  other routes address.
- All three validation layers run before the response, against `rp` at
  the configured `mcp_server_url`: a missing `mcp_server_url` is `400`, an
  unreachable `rp` is `502`, and any validation failure (unknown document,
  schema violation, unknown tool, bad parameters) is `400` carrying the
  issues — the run fails to start loudly, before any hardware moves.
- **The run's own lease** is taken after validation and before the
  response ([The run's lease](#the-runs-lease)). An acquire `rp`
  refuses, because another workflow holds one of the run's trains or the
  mount, answers `409 Conflict` carrying `rp`'s refusal, which names that
  lease's handle and holder, and nothing runs. A night's lease holds
  every train, so a `POST /runs` while a night holds its lease is
  refused this way.
- **One run at a time.** A `POST /runs` while a run is `running` or
  `paused` answers `409 Conflict` naming the active run, and so does one
  while the night schedule holds the slot for its own steps
  ([Night Schedule](#night-schedule)), naming the night. The service
  drives one rig; two documents contending for the mount is never what
  anyone meant.

### `GET /runs/{id}`, `GET /runs`

```jsonc
{
  "run_id": "run-6f1c0e2a…",
  "session_id": "2026-09-03-night",
  "workflow": "deep_sky",
  "state": "paused",               // running | paused | complete | failed | stopped
  "paused_reason": "safety",       // while paused: safety | rp_outage
  "paused_detail": "rp refused the call for safety (JSON-RPC error -32010): …",
  "started_at": "2026-09-03T19:32:01Z",
  "ended_at": null,
  "outcome": null                  // set once ended — see below
}
```

`outcome` is the run's outcome payload: `{ "workflow": "<name>", "outcome":
"complete" | "failed" | "stopped", "error": "<message when failed>" }`
plus any values the document placed under `session.report.*` (the
conventional place for a document to accumulate its summary — e.g.
frames per filter; the fixed `workflow`/`outcome`/`error` keys win on a
name collision). Ended runs stay listed until the service restarts; an
unknown id is `404`. `GET /runs` lists every run the process knows,
newest first.

### `POST /runs/{id}/stop`

Ends a run: `202` with the run's record, `409` when it has already
ended, `404` when unknown. A running run stops at its next safe point —
the in-flight tool call completes first (a capture finishes its
exposure), then enclosing `finally` blocks run best-effort, and the run
ends as `stopped`. A paused run stops at once, without `finally` blocks
(§ Safety Behavior). The blackboard and manifest are deleted either way.

### The run's lease

A run works under `rp`'s train lease as
[rp.md § Train Lease](rp.md#train-lease) defines it.

Every run works under a train lease, so that no other workflow acts on
its trains between two of its calls. A run the night starts works under
the night's lease ([The night's lease](#the-nights-lease)) and takes
none of its own. A run started outside a night, by an operator's
`POST /runs`, takes a lease of its own:

- **What it holds.** The imaging train its `train_id` parameter names,
  `rp`'s guiding train with it when its `guide` parameter is `true`, and
  the mount. The parameters are read as bound, a default the document
  declares included, and `rp`'s guiding train is the train
  `get_target_context` lists with the purpose `guiding`. A document that
  declares no `train_id` leases every train `get_target_context` lists,
  as a night does: `session-runner` cannot tell what such a document
  works with. The acquire is `{lease_id, train_ids, claim_mount: true,
  idle: "5m", holder: "session-runner run <session_id>"}`, `lease_id`
  being a fresh UUID. Every shipped document names its imaging train in
  `train_id`.
- **When it is taken.** After validation and before `POST /runs`
  answers. The run writes the id into its manifest before it sends the
  acquire, so a resume after a crash in the middle of it still knows the
  id. A refused acquire answers `409 Conflict` (§ `POST /runs`), and an
  acquire that cannot reach `rp` answers as `rp` being unreachable;
  either removes the manifest before `POST /runs` answers, so the run
  never started and nothing resumes it.
- **When it is released.** When the run ends, complete, failed or
  stopped, once its `finally` blocks have run.

Under either lease:

- **The engine passes the lease on every call.** It adds the lease's id
  as `lease_id` to every tool call of the run whose tool declares that
  parameter in `rp`'s catalog, poll triggers' calls included: every
  actuating tool, and the provider tools that act on a train
  (`focus_train`, `determine_filter_offsets`, `train_flats`,
  `take_flats`, `build_guide_darks`), which then run under it. Reads
  declare none. The securing calls `rp` lets through every lease
  (`park`, `abort_slew`, `stop_guiding`, `pause_guiding`, `close_cover`,
  `calibrator_off`, `start_warmup`) declare an optional `lease_id` too,
  and the engine passes it, so the lease stays alive through them. A document names no lease,
  and an `args` that names `lease_id` fails validation
  ([Validation](#validation)).
- **Renewal.** A call under the lease renews it when it ends. While no
  call under it is in flight, as through a document's `wait`
  (`deep_sky.json` waits five minutes at a time for a target to rise),
  `session-runner` renews it every minute (`renew_train_lease`).
  The window holds five renewals, so a renewal or two that does not
  reach `rp` costs nothing, and a `session-runner` that died frees the
  trains five minutes after its last call. A renewal refused as not
  held stops the renewals until the lease is taken again.
- **Losing it.** The unsafe transition ends the lease, a restart of
  `rp` forgets it, renewals that cannot reach `rp` for the whole window
  let it end idle, and an operator can release it by its handle. The run
  learns of it from the refusal of its next call
  (`lease '<lease_id>' is not held: <why>`), as
  [Safety Behavior](#safety-behavior) tabulates. After any end but a
  release, the lease's taker takes it again with a fresh id: the night
  takes the night's lease again, and a run outside a night takes its
  own, writing the new id into its manifest. A call `rp` refused itself
  is sent again under the new id. It goes on when it is ungated, a dark
  or a panel flat, and meets the safety gate, which pauses the run,
  when it is gated and conditions are unsafe. A call whose refusal came
  from inside it, a provider tool's, is a workflow error the document's
  `retry` and `try` decide on. A lease
  `rp` reads `released`, or a re-acquire `rp` refuses because another
  workflow took a train in between, ends the run as `failed` with the
  refusal as its error, and a run of the night's ends the night with
  it.
- **The id stays the holder's.** It is kept in the run's manifest and
  in `night.json` alone. `GET /runs` and `GET /night` never show it,
  since whoever presents the id acts as the lease's holder.

### Self-resume on startup

A run is operator-started, so a `session-runner` restart — a crash, a
Sentinel restart, a package upgrade — must not lose it. On
startup, with `resume_on_start` (default `true`), every run manifest in
`state_dir` is resumed — reserved in the run registry *before* the
server starts serving, so a `POST /runs` arriving at boot cannot take
the slot from it: the service waits for a reachable `rp` (backing off
1 s → 30 s, unbounded — the boot order is not the run's fault) and for
safe conditions, then
re-executes the document from the root with
`params._recovery.reason = "engine_restart"`, under the run's original
`run_id` and `session_id`. With `resume_on_start: false` the manifests
are left in place and logged.

A resumed run goes on under its lease ([The run's lease](#the-runs-lease)):
a run of the night's under the night's lease,
whose id `night.json` keeps ([Night Schedule → Restarts](#restarts)),
and a run started outside a night under its own, whose id its manifest
keeps. A restart of `session-runner` leaves the lease live in `rp` until
its idle window has passed, so the resume renews it before the document
re-executes, and takes it again with a fresh id only once it has ended
([Re-entrancy Contract](#re-entrancy-contract), step 2).

This is the carve-out workspace tenet 3 grants, not an exception to it:
the tenet forbids actuation on a service start *without* an operator or
workflow decision, and a manifest exists only because an operator
started that run and nothing ended it — a crash is not a decision to
stop. Resuming is that decision continuing, and the resumed document
moves nothing until `rp` reports safe conditions. An
operator who wants a restart to stay passive sets `resume_on_start:
false` (or stops the run first: an ended run leaves no manifest), and
with a `night` block removes the block too: the night schedule acts
after a start whatever `resume_on_start` says
([Night Schedule → Restarts](#restarts)).

### Lifecycle

```
POST /runs ─► running ──(safety: cancelled / SafetyUnsafe)──► paused(safety) ──(safe)────────┐
                ▲                                                                            │
                │      ──(request-level failure)──────────────► paused(rp_outage) ─(rp back,│
                │                                                  │               safe)────┤
                │                                                  └─(rp_outage_grace)─► failed
                └── re-execute from the root, params._recovery.reason set ◄─────────────────┘
              running ──(on_unsafe pause: safety_changed to unsafe,
                         or the lease ended at the unsafe transition)──► paused(safety)
           POST /runs ──(on_unsafe pause, rp reads unsafe)──► paused(safety) ──(safe)──► running, from the start
              running ──(tree completes)──► complete
              running ──(uncaught workflow error)──► failed
              running / paused ──(lease released, or not taken again)──► failed
              running / paused ──(POST /runs/{id}/stop)──► stopped
```

## Night Schedule

With a `night` block in its configuration, `session-runner` runs the
rig's night itself, in **sessions**. A session's start has `rp` power
the rig up, checks each camera for a wedge, opens the covers and starts
the cooldown; the session then runs the configured runs it has left,
one after another; and its end ends whatever run is active, parks the
mount, runs the configured end runs, panel flats for the lights the
session took among them, warms the cameras, closes the covers and has
`rp` power the rig down. The first session starts at dusk. A session ends at dawn, once it
has no run left, or once its run has been paused for safety for
`secure_after`, and every end is the same; after a spell, a night with runs left starts
another session once the roof reads open ([Sessions](#sessions)). Each
session runs under one train lease on every train and the mount, taken
once its wait for safe conditions ends and released after its end's
last step ([The night's lease](#the-nights-lease)). A night
with no configured run does nothing at dusk. Without a `night` block
nothing is scheduled, and a run starts only on `POST /runs`.

The schedule is code in this service, an MCP client of `rp` beside the
run engine, not a document. One document runs at a time, so a dawn
document could not start while an imaging run holds the run slot, and a
run paused for safety runs none of its cleanup until the pause lifts: a
night that ended under cloud would never reach dawn, and the camera would
stay cold all day. The loops over devices are `rp`'s: `power_up`,
`power_down` and `check_camera` take a step of the night over every
device it touches ([rp.md § Power
Switching](rp.md#power-switching);
[daily-power-cycle.md](../plans/archive/daily-power-cycle.md#decisions),
decision 12).

### `night` configuration

```jsonc
"night": {
  "dusk_offset": "-30m",
  "dawn_offset": "0s",
  "settle": "30s",
  "warmup_timeout": "45m",
  "secure_after": "10m",
  "runs": [
    { "workflow": "sky_flat",
      "params": { "train_id": "main", "site_latitude_degrees": 47.6,
                  "filters": [ { "name": "L", "count": 20 } ],
                  "binning": "1x1", "readout_mode": "High Gain Mode 16BIT",
                  "gain": 30, "offset": 30 } },
    { "workflow": "deep_sky", "params": { "train_id": "main" } }
  ],
  "end_runs": [
    { "workflow": "night_flats", "params": { "train_id": "main", "count": 25 } }
  ]
}
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `dusk_offset` | signed duration | `"0s"` | When dusk starts, from the evening end of civil twilight (`get_twilight`'s `begin_utc`, the Sun sinking below −6°). A leading `-` is earlier: sky flats need dusk before that end |
| `dawn_offset` | signed duration | `"0s"` | When dawn starts, from the morning end of civil twilight (`get_twilight`'s `end_utc`) |
| `settle` | duration | `"30s"` | Passed to `power_up`: the time the devices get between their outputs going on and their services restarting |
| `warmup_timeout` | duration | `"45m"` | How long an end waits for the cameras' coolers to stop before it applies the cut rules, how long an output whose camera cannot be read stays on after the end's `start_warmup`, and how long a session's start waits for a cooler left running to stop before its power-up |
| `secure_after` | duration | `"10m"` | How long the night's run stays paused for safety, from its pause, before the session ends: the cameras warm, the mount parks, the covers close and the rig powers down, and a night with runs left starts another session once the roof reads open ([Sessions](#sessions)). A run that resumes sooner ends nothing. `"0s"` ends the session at the pause |
| `runs` | array | `[]` | The documents the night runs, in order, each `{ "workflow", "params" }` as in a `POST /runs` body. With none, dusk does nothing ([A night](#a-night), step 1) |
| `end_runs` | array | `[]` | The documents each session's end runs, in order, before it warms the cameras, each `{ "workflow", "params" }` as in `runs` ([A night](#a-night), step 7). The end runs whatever the weather, so each document must declare `on_unsafe: continue`, a document of darks, bias or panel flats, or one that moves nothing |
| `end_runs_timeout` | duration | `"2h"` | How long a session's end waits for its end runs, all of them, from the first one's start, an end before dawn's past dawn included: past it the end stops the end run still going, starts none after it, and goes on to warm the cameras. A document's own `max_duration` bounds nothing ([Document format](#workflow-documents)) |

The block is checked at load as far as `session-runner` can check it
without `rp`: each offset lies within ±6 h, `settle` is at most `5m`
(the longest `power_up` takes), every `runs` and `end_runs` entry's
`workflow` resolves in `workflows_dir` and passes the schema layer, and
its `params` bind to the document's declarations, and every `end_runs`
document declares `on_unsafe: continue`: one that pauses for safety
would hold the end of a session the roof ended until the roof opened.
A `runs` or `end_runs` document's `night` parameter, when it declares
one, is a string the config leaves out, since the schedule fills it with
the night's date. A bad block fails the
start, naming the field, and so does a `night` block without
`mcp_server_url`: the night runs through `rp`. The catalog layer runs when the run starts,
against the live `rp`.

### A night

The schedule works one night at a time. It reads `get_twilight` with
`kind: "civil"` for the night ahead, and dusk and dawn are the window's
two ends plus their offsets. A night whose window lacks an end (a site
with no civil darkness that night) is skipped with a `warn!`. Steps 1 to
5 are a session's start, step 6 its runs and step 7 its end
([Sessions](#sessions)).

1. **Dusk.** A night with no configured run (an empty `runs`) does
   nothing, at dusk or at dawn: it takes no lease, powers nothing, cools
   nothing, opens no cover and runs no dawn. A night the last process
   left past its dusk, its `night.json` in a phase after `waiting`, still
   runs its dawn and the checks after it once its runs are removed,
   since its dusk may have powered the rig. An operator who runs a night by hand
   powers up, cools and secures the rig with direct `rp` calls, which
   need no lease on devices no lease holds, and starts each document
   with `POST /runs`, whose run takes its own lease
   ([The run's lease](#the-runs-lease)). Otherwise, at dusk, and after an
   end that leaves runs to start before dawn, the schedule reads `get_safety_status` every
   `safety_poll_interval`, woken early by a `safety_changed` event, until
   `overall` reads `safe`, and goes no further until then. While a run an
   operator started holds the run slot, it waits for that run to end as
   well, since the power-up restarts the services the run's devices are
   on. It then takes the night's lease
   ([The night's lease](#the-nights-lease)), trying again every minute
   while another workflow holds one of its trains or the mount. It waits
   until dawn at most: a night whose roof stays shut, whose slot an
   operator's run holds all night, or whose trains another workflow
   holds all night, takes no lease, powers nothing and starts no run, and
   the schedule logs at `info!` that it did not.
2. **Power-up.** From here until its first run starts, the schedule
   holds the run slot itself, so that no run starts under the power-up,
   the camera check or a wedge retry, and it hands the slot straight to
   that run. With no run to start (every run refused, a `power_up`
   refused as a whole), the session ends (step 7). It reads
   `get_power_map` and records in `night.json` the daily outputs that do
   not read on, those whose box it cannot read among them: those are the
   outputs this start powers up, whatever a later `power_up` reports after
   a crash in the middle of this one. A camera on a daily output that
   reads its cooler running (`get_camera_info`'s `cooler_running`) is
   warmed first: `start_warmup`, and a wait until no such camera reads
   its cooler running, polled every 30 s and woken early by
   `cooler_warmup_complete`, for at most `warmup_timeout`. A power-up
   restarts and reconnects a service whose output was already on, and a
   `zwo-camera` connect runs `ASIInitCamera`, which stops a running TEC
   abruptly ([zwo-camera.md](zwo-camera.md), C5). No cooler `rp` commands
   runs again before the cooldown, so a wedge retry finds none reading
   running. A QHY600M runs its own from power-on, at a low drive no driver
   reports ([qhy-camera.md](qhy-camera.md#cooling), K5), so a wedge retry
   cuts that one running, as every cut of its power does. Then `power_up {settle}` switches every daily output on,
   restarts each service with a device on them and connects every
   device. A device that fails to connect is logged at `warn!` and the
   night goes on without it, while `rp`'s reconnect supervisor goes on
   trying it.
3. **Camera check.** Each camera the power-up connected takes
   `check_camera`, but one that `power_up` reports with `wedge_check:
   false`, which the night passes over: its `rp` roster entry marks a
   camera another client exposes for itself through the night, whose
   exposure a check would collide with ([rp.md § Checking a camera for a
   wedge](rp.md#checking-a-camera-for-a-wedge)). A camera reported
   without the flag is checked. On `wedged` the schedule cycles the
   camera's daily outputs, `power_down` and then `power_up` with exactly
   those outputs, under the cut rules below, and checks once more every
   camera on those outputs, since the cycle power-cycled each of them,
   but one that `get_power_map` reports with `wedge_check: false`. A
   camera passed over is never cycled for a wedge of its own, and is
   cycled with a wedged camera on its output all the same. The `power_up`
   follows whatever the cut came to, so every device `power_down` held
   out connects again. A second `wedged`, an output the cut rules leave
   on, a cut that fails, or a camera no daily output feeds, gives a
   camera up for the night with a `warn!`. `unavailable` is logged at `warn!`, with no retry. The night
   goes on either way. A camera given up is not checked again that night,
   a restart of `session-runner` included.
4. **Covers.** `open_cover` for each calibrator the power map lists:
   the covers the end closes. One on an output that reads off has no power
   to open with, and is left alone. `open_cover` is gated, and the start has already
   waited for the roof to read safe. A cover that fails to open (refused
   while the roof reads unsafe again, or a cover that does not answer)
   is logged at `warn!` once and tried again every 5 minutes while
   `get_cover_state` does not read it open, until the session ends, or until `rp`
   reports the cover moved (`open_cover_complete` or
   `close_cover_complete` for it, [rp.md § Events](rp.md#events)): a run
   that closed it, for darks or panel flats or for a wait with no
   target, keeps it closed. The night
   goes on meanwhile.
5. **Cooldown.** `start_cooldown`.
6. **Runs.** Each `runs` entry starts in turn, as a `POST /runs` with its
   `workflow` and `params` would start it, under the session id
   `night-<date>-<n>`, which carries its index in the list, and under
   the night's lease, taking none of its own. A document that declares
   a `night` parameter, a string the config does not set, is given in it
   the night's date: the shipped sky documents then leave the cameras
   cooling when they end, since the session's end warms them after its
   end runs. The next
   starts once it has ended, however it ended. A start that fails at the
   request level, `rp` unreachable, is retried as § Errors retries any
   step, until dawn; a run `rp` refuses (the catalog layer) is logged at
   `warn!`, and the next starts. No run an operator starts can begin
   in between: its own lease would name trains the night's holds. A run
   a session's end stopped is started again by the next session, from
   its beginning, and the runs after it follow; a run that ended
   otherwise is not started again. Once no run is left, the session
   ends.
7. **The end.** A session ends at dawn, once it has no run left, or
   once its run has been paused for safety for `secure_after`
   ([Sessions](#sessions)). The end stops the active run as
   `POST /runs/{id}/stop` ends it, the operator's included: a running run
   at its next safe point with its `finally` blocks, a paused one at once.
   It waits 10 minutes at most for the run to end; a run still ending
   then is left to end, and the end goes on. From the moment that run lets
   the slot go until the end's `power_down` returns, or step 6 skips it, the
   schedule holds the run slot itself, or hands it to an end run, so that
   no other run starts under the end. The end runs under the night's
   lease, taking one first when the session holds none live, as below
   ([The night's lease](#the-nights-lease)). Every
   step of the end is an ungated tool, or a document that declares
   `on_unsafe: continue`, so the end runs whatever the weather:
   1. `park`, first, so that the mount waits out the end runs and the
      warm-up at its park, not tracking the last target;
   2. the end runs (`end_runs`), in the end of a session the night
      started, the one in progress when the end begins: each starts in
      turn as a `POST /runs` would start it, under the night's lease and
      the session id `night-<date>-end-<n>`, which carries its index in
      `end_runs`, once the one before it has ended, however it ended,
      the schedule's hold of the slot handed to it and taken back once
      it has ended. A document that declares a `night` parameter, a
      string the config does not set, is given in it the date of the
      night the session belongs to, which a restart or a wait can carry
      the end past. The end waits for its end runs until
      `end_runs_timeout` has passed from the first one's start, an end
      before dawn included, since panel flats need no darkness: past it,
      it stops the end run still going as `POST /runs/{id}/stop` stops a
      run, waits 10 minutes at most for it to end, starts none after it,
      and goes on. A start `rp` cannot be reached for is retried, as
      every step of the end is, until the end's own deadline, dawn for
      an end before dawn; a run `rp` refuses (the catalog layer) is
      logged at `warn!`, and the next starts. The end runs are owed to
      the session whose start powered the rig up, as `night.json`
      records ([Restarts](#restarts)), and an end runs them only while
      they are owed, clearing them once it has run them or passed them
      over. Dawn's end after an earlier end, or after a roof that stayed
      shut, owes none, since the rig took no frame since the last end,
      or is down. An end passes them over when its stopped run has not
      ended in its 10 minutes, since that run still holds the slot, and
      after an operator released the night's lease, since the operator
      has the rig.
      `night_flats.json` is the end run that takes the session's panel
      flats ([`night_flats.json`](#night_flatsjson-the-nights-panel-flats)),
      and `exposure_model.json` the one that keeps the exposure model
      current
      ([`exposure_model.json`](#exposure_modeljson-the-nights-model-upkeep));
   3. `start_warmup`, which returns without waiting for a ramp and ramps
      in the background. It is the session's first warm-up: the night's
      runs leave the cameras cooling (step 6), so its end runs, darks and
      panel flats, take their frames at the cooling setpoint;
   4. `close_cover` for each calibrator the power map lists, a daily
      output's before its power goes; one on an output that reads off
      has no power to close with, and is left alone. A cover that fails to close holds
      its output (the cut rules below), and the checks after the end try it
      again. A cover on an output the map does not list is out of the
      schedule's sight, and the imaging document's to close;
   5. a wait until no camera on a daily output reads its cooler running
      (`get_camera_info`'s `cooler_running`), polled every 30 s and woken
      early by `cooler_warmup_complete`, for at most `warmup_timeout`;
   6. the cut rules over the daily outputs that do not read off, and
      `power_down` with the outputs they allow, skipped when they allow
      none. An output whose box cannot be read (`on: null`), or whose cut
      `power_down` reports with an `error`, joins the outputs the end left
      on with that reason, and the checks after the end try it again.

   The night releases its lease once step 6 has returned, or once the
   cut rules allowed no output.

   At dawn the end runs every morning of a night with a configured run,
   whether or not a session is running: a daily output that reads on at
   dawn goes back to the rig's daytime state, and after an earlier end
   each step finds its work done or its output off. An end with no live
   lease, after a roof that stayed shut, a night that ended, an earlier
   end or the unsafe transition that ended the session's, takes one
   first, on the same trains and the mount, under a fresh id. While
   another workflow holds a train, the end waits for its release, trying
   again every minute until the next dusk, and secures the rig once it
   holds the lease.
8. **After an end**, with the lease released, the schedule checks every
   output the end left on each
   5 minutes until the next session's power-up or the next dusk, and
   cuts each once its reason has cleared, through `power_down` with that
   output. The checks carry no
   lease: a check refused because another workflow's lease holds a
   device on the output is tried again at the next check, as any check
   that fails is. A check of an output
   the mount holds calls `park` again first while the mount does not read
   parked, three times in all at most, since a park that failed at the end
   (the mount briefly unreachable, a park that timed out) otherwise holds
   the mount's output, and every device on it, until the next start. After the
   third failed park the schedule logs at `warn!` that the mount stays
   unparked, and leaves its output on until the next start. When the schedule sees
   `rp` come back from a restart while an output is held for a running
   cooler (its event stream drops and reconnects, or a call fails at the
   request level and then answers), it calls `start_warmup` once: the
   restart emptied `rp`'s record and left any ramp it cut short at its
   last setpoint, and the call warms exactly those cameras. Without an
   `rp` restart nothing calls it again, so a camera an operator cools by
   day is left alone. A check of an output
   whose cut failed, or whose box could not be read, first connects the
   devices on it again through `connect_device`: `power_down` held them
   out before its cut, and a mount still held out fails every park and
   every pose read. A check of an output held for a cover calls
   `close_cover` again first, three times in all at most, as for the
   park: after the third failed close the schedule logs at `warn!` that
   the cover stays open, and leaves its output on until the next start. Once the
   checks after dawn's end have cut every output it left on, or at the
   next dusk, `night.json` moves to the next night, in phase `day` or
   `waiting`.

The schedule learns the daily outputs and the devices on them from
`get_power_map`.

### Sessions

A night runs in sessions. A **session** is a start ([A night](#a-night),
steps 1 to 5), the night's runs it has left (step 6) and an end (step
7). The first starts at dusk. A session ends:

- at dawn;
- once it has no run left: its runs are done, or none could start;
- once its run has been paused for safety for `secure_after`.

Every end is the same, whatever ended the session, its end runs
included, so a session the roof ended takes its panel flats with the
roof shut; and so is every start. After an end before dawn, a night with runs left starts another
session: while the roof stays shut it waits, the checks of what the end
left on running (step 8), and once the roof reads safe its start takes
the lease as at dusk, then powers the rig up, checks the cameras, opens
the covers and cools. The run the end stopped starts again from its beginning and
finds its own place: `deep_sky.json`'s progress is `rp`'s target
store's, and `sky_flat.json` ends at a frame too dark for its window. A
night with no run left waits for dawn with the rig down. An end, once
begun, runs to its last step, even when a spell that set it off ends
meanwhile; the next session starts after it.

**An unsafe spell.** `rp`'s unsafe transition has already done what
cannot wait: it has cancelled the run's sky work, parked the mount,
closed every cover and ended the night's lease
([rp.md § SafetyMonitor Polling](rp.md#safetymonitor-polling)). The
run reacts as its document's `on_unsafe` declares
([Safety Behavior](#safety-behavior)): the shipped sky documents pause,
and a document of darks or panel flats, `night_flats.json` among them, or
one that takes no frame, as `exposure_model.json`, carries on and can
finish, which keeps the session going. A run paused for safety for
`secure_after` ends the session; one that resumes sooner re-executes from
the root, and the sky documents open their train's cover and cool at every
start, and unpark the mount before they point it
([`deep_sky.json`](#deep_skyjson-the-night-cycle-document),
[`sky_flat.json`](#sky_flatjson-the-twilight-adaptation-document)). The
grace counts from the pause: a run that would start while the roof is
shut pauses before its first instruction, and its grace starts then. A cover no
run opens stays closed until the next session's start. A start in
progress goes on through a spell: its `open_cover` meets the gate, and
is tried again as step 4 tries any cover that fails to open.

### The night's lease

The night holds a train lease ([rp.md § Train Lease](rp.md#train-lease))
through each session, from the end of its start's wait for safe
conditions to after its end's last step, so that no other workflow acts
on the rig in between: a dark
build, a flats run or an operator's run started meanwhile is refused at
once, naming the night.

- **What it holds.** Every train the night's steps and runs reach, and
  the mount. Its steps reach every device on a daily output, every
  camera and every cover the power map lists, and its runs slew, guide
  and capture through the imaging and the guiding train, so on a rig the
  lease names every train `rp` has, as `get_target_context` lists them
  with each train's purpose. The acquire is
  `{lease_id, train_ids, claim_mount: true, idle: "5m", holder:
  "session-runner night <date>"}`, `<date>` being the night's date as
  `GET /night` names it, and `lease_id` a fresh UUID.
- **When it is taken.** Once a session's wait for safe conditions ends,
  just before the power-up ([A night](#a-night), step 1). A night whose
  roof stays shut until dawn takes none, so darks and panel flats run
  freely meanwhile, and so does a night between an end and its next
  session. While another workflow holds one of the trains or the
  mount, `rp` refuses the acquire, naming that lease, and the night
  tries again every minute, each attempt under a fresh id, until it is
  granted or dawn comes.
- **Every call carries it.** Each call the night makes on what the lease
  holds carries its id: `power_up`, `check_camera`, the wedge retry's
  `power_down` and `power_up`, `open_cover` and its retries,
  `start_cooldown` and the end's `power_down`. The night's runs work under
  it, and the engine passes its id on every call of theirs that takes
  one, the provider tools included, which then run under it
  ([The run's lease](#the-runs-lease)). The end's warm-up, park and
  cover closing are securing calls, which pass every lease; they carry
  its id, so the lease stays alive through them.
- **Renewal.** A call under the lease renews it when it ends. While no
  call under it is in flight, `session-runner` renews it every minute:
  through the start's wait for a running cooler, a document's waits,
  and the end's waits for the run to end and for the coolers to stop.
- **After an unsafe spell, an idle end or an `rp` restart.** The unsafe
  transition ends the lease, a restart of `rp` forgets it, and renewals
  that cannot reach `rp` for the whole idle window let it end idle. The night learns of
  it from the refusal of its next call or renewal
  (`lease '<lease_id>' is not held: <why>`), and takes the lease again,
  with a fresh id, before its next call that needs it: when a run paused
  for safety resumes ([Re-entrancy Contract](#re-entrancy-contract)), and
  at once in the middle of a start's steps. A re-acquire that `rp`
  refuses, because another workflow took a train in between, ends the
  night. An end takes its lease as dusk does, waiting while another
  workflow holds a train ([A night](#a-night), step 7), and so does a
  session's start after an end, whose lease the end released.
- **An operator's release ends the night.** A refusal whose why is
  `released by an operator` is an operator's force release, made to
  recover a device by hand ([rp.md § Train Lease](rp.md#train-lease)).
  One whose why is `released by its holder` names a lease the night
  released itself, after an end, and ends nothing:
  the night takes the lease again with a fresh id when it next needs
  one.
- **A night that ends** ends its active run as `failed`, with the
  refusal as its error, starts no other, stops its covers' retries, and
  logs the refusal at `warn!`; a refused re-acquire's names the lease
  that holds the train. `night.json` records no lease and no run left to
  start, in phase `after_end`. Its session runs no end then, since another workflow, or an
  operator working by hand, now has the rig: the end runs at dawn, under
  a lease it takes then ([A night](#a-night), step 7).
- **The release.** After an end's last step; the checks after an end
  run without the lease.
- **The id in `night.json`.** The night writes each id to `night.json`
  before it sends the acquire, so a crash in the middle of one still
  knows it, and removes it once the release has answered
  ([Restarts](#restarts)).

The idle window is 5 minutes: it holds five renewals, so a renewal or
two that does not reach `rp` costs the night nothing, and a
`session-runner` that died frees the rig five minutes after its last
call, while a restart that takes less finds the lease live.

### The cut rules

Before it calls `power_down`, at an end, in the checks after one, and
for a wedge retry, the schedule takes off its list:

- every output that feeds a camera whose `cooler_running` reads `true`:
  its TEC is still driving the sensor cold. A cut is the TEC switching
  off, abruptly, so only a running TEC makes it a shock to the sensor; once
  the warm-up has ramped the TEC off, a cut changes nothing thermally.
  `cooler_running` reads the TEC's drive as well as `CoolerOn`, which a
  driver can hold in its process alone: `qhy-camera` reads `CoolerOn`
  false in a process started after the cooler was engaged, while its TEC
  regulates on. A cooler the camera runs on its own, which no driver
  reports, reads `false`: a QHY600M runs one from power-on at a low drive
  ([qhy-camera.md](qhy-camera.md#cooling), K5), so an output that feeds
  one `rp` did not cool is cut with it running, about 12 °C below the
  focuser's probe, and on one `rp` did cool the warm-up's closing `CoolerOn(false)`
  has stopped it. `null`, a camera with no cooler, cuts;
- every output that feeds a camera the schedule cannot read: one `rp`
  holds no session with, after a `connect_device` for it has failed, or
  one whose `get_camera_info` fails. It stays on until `warmup_timeout`
  has passed since the end's `start_warmup`, and is cut then: an unreadable
  camera has had the warm-up's whole time to warm, and holding its output
  for good would keep a wedged camera wedged and its fan running all day;
- every output that feeds the mount while `get_park_state` reads
  `at_park` false, or `park_matches_power_up_pose` anything but `true`,
  or fails;
- every output that feeds a calibrator the power map lists whose
  `get_cover_state` reads neither `Closed` nor `NotPresent`, or fails:
  a cover whose power goes while it is open stays open until the next
  start powers it.

The mount's output is cut only when `park_matches_power_up_pose` reads
`true`: `null`, a mount whose driver offers no such check and whose `rp`
entry sets no `power_cut_keeps_pose`, keeps its power through the day.
For a wedge retry, an output `night.json` records as not reading on
before the session's power-up feeds no running cooler and
no camera that warmed by day, since every camera on it was unpowered
until that power-up, so
only the mount's and the cover's rules can hold it; the camera rules,
the unreadable camera's among them, do not apply to it. On such an output the mount's rule
skips `at_park`: the night has not moved the mount since that power-up
seeded it, and a driver restarted by the power-up need not remember that
it was parked (`star-adventurer-gti` reads `AtPark` false in a new
process); `park_matches_power_up_pose` reading anything but `true`, or
a failed read, still holds the output. On an output that was already
on, the mount may have been left away from its park by day, so every
rule applies as at an end, except that an unreadable camera holds the
output outright: no warm-up has run this session to time it from, and
the camera is given up. Each output left on is
logged at `warn!` once, with its reason, the re-checks that follow at
`debug!`, and the cut that ends it at `info!`.
The rules are the schedule's, not `power_down`'s, which cuts what it is
given ([daily-power-cycle.md](../plans/archive/daily-power-cycle.md#decisions),
decisions 15 and 16). A sensor whose running TEC is cut can frost, and a
mount cut away from its power-up pose comes back with its position lost.

### Restarts

The schedule keeps its place in `<state_dir>/night.json`, written with
the workspace atomic-write pattern at every change: the night's date,
dusk and dawn, its phase (`day`; `waiting`, a session's wait for safe
conditions and the lease; `power_up`; `camera_check`, which lasts
through the covers and the cooldown; `runs`, written once the cooldown
has begun; `end`; `after_end`, after an end, its checks running: until
a night with runs left reads the roof safe, or until dawn), when the
night's run paused for safety, the
daily outputs that did not read on before
the session's power-up, the index of the next run to start (moved on as
each run ends, and left on a run an end stopped), the
covers still to open, the cameras it gave up, whether the session is
owed its end runs (set as its start powers the rig up, cleared once its
end has run them or passed them over), the
time of the end's `start_warmup`, the outputs the end left on, and the id of
the night's lease from just before its acquire until its release
([The night's lease](#the-nights-lease)). A start reads it and
carries on, at any time of day. A start whose offsets or site move the
night's dusk or dawn keeps its place in that night, with the new times.
A configured night is the operator's standing decision to run every night, power, cooling, runs and dawn
alike, which
[tenet 3](../workspace.md#project-tenets) names beside `rp`'s safety
response ([daily-power-cycle.md](../plans/archive/daily-power-cycle.md#decisions),
decision 13). The file stays with its night through dawn's end, and
moves to the next night only once the checks after that end have
nothing left to cut, in phase `day`, or at the next dusk; so a `day`
file is the night ahead's, and says the latest dawn is done. The cases below are
taken in order, and the first that matches decides:

1. **A dawn still owed.** The latest dawn has passed and the next dusk
   has not, and nothing shows that dawn done. This night is the night
   whose dawn passed latest; its dawn is owed when there is no file, the
   file is an earlier night's, or the file is this night's and shows no
   end begun since that dawn, a `day` file among them (the service was
   down from before its dusk until after its dawn). A file already moved to
   the next night shows this dawn done. The end runs from its first
   step, then the checks after it until dusk. One dawn settles every dawn a long outage missed, and a
   first start in the day, with every service started on powered devices
   (decision 2), puts the rig in its daytime state. Every step of the end
   is idempotent.
2. **Between a dusk and its dawn, with no file, an earlier night's, or
   this night's still in phase `day`:**
   the schedule takes up this night at a session's safety wait, and
   takes its lease and powers the rig up once the roof reads open.
3. **`day`, or `after_end`:** the schedule waits for the next dusk, or
   for the dawn whose end is still to run, running the checks after the
   last end meanwhile; by night, a night with runs left goes on to its
   next session's wait once the roof reads safe.
4. **`waiting`:** back to the safety wait.
5. **`power_up` or `camera_check`:** after the safety wait, and its
   wait for a run an operator started (a self-resumed one included) to
   end, the schedule takes the slot again and runs `power_up` from the
   top, then the camera
   check of every camera not already given up, and the steps that follow
   it. A second round of service restarts at a start costs seconds, and
   leaves no service on an SDK that saw its device go. The outputs
   recorded as not reading on before the session's power-up stay recorded, so a wedge
   retry still treats them as powered up by this start.
6. **`runs`:** a run the self-resume picks up
   ([Self-resume on startup](#self-resume-on-startup)) names its own
   index in its session id, `night-<date>-<n>`, and counts as the
   night's only when the configured run at that index is its workflow:
   the schedule waits for it and goes on from run n+1, whatever `night.json`'s index says, so a
   crash between a run's start and the file's next write neither repeats
   nor skips a run. With no such run, the schedule starts the run
   `night.json` names. A crash in the moment between a run's end and the
   file's move to the next index starts that run once more, which a
   planner-driven document absorbs: it re-asks the planner and finds its
   goals met. With `resume_on_start: false` nothing is picked up, the
   run's manifest stays where it is, and the schedule goes on with the
   run after the one the manifest names. The retries of the covers
   `night.json` records as still to open go on.
7. **`end`:** the end runs again from its first step, every step being
   idempotent, and the night goes on as after any end
   ([Sessions](#sessions)). A run the self-resume picks up that counts
   as the night's, as in case 6, is the run the end was stopping, and
   is stopped again, and so is an end run it picks up. While the file
   records the end runs owed, they start again from the first: a flats
   document reads again which lights tonight's flats do not cover yet,
   so the flats the first process took are not taken twice. Once the end
   has run them or passed them over, the file records none owed, and the
   end taken up again starts none.

A pause the file records goes on across the restart, its grace counted
from the pause, not from the restart.

**The lease across a restart.** A restart of `session-runner` leaves the
night's lease live in `rp` until its idle window has passed, so a start
that finds a lease id in `night.json` renews it before its first call
under it. While the lease is held, the night goes on under it, its
run's resume included ([Self-resume on startup](#self-resume-on-startup)).
Once it has ended, at the unsafe transition, idle or with a restart of
`rp`, the night takes it again with a fresh id, as after an unsafe
spell. A re-acquire `rp` refuses ends the night, and so does a lease
`rp` reads `released by an operator`. One it reads `released by its
holder` the night released itself, the restart coming before it removed
the id, and the night removes the id and goes on as after that release
([The night's lease](#the-nights-lease)). In phase
`waiting` the id is that of an acquire the last process sent: if it is not
held, the night releases it and goes back to its attempts with a fresh
id.

`resume_on_start: false` keeps a start passive for runs, and does not
hold the schedule: an operator who wants no night removes the `night`
block.

### `GET /night`

```jsonc
{
  "phase": "runs",                 // off | day | waiting | power_up | camera_check | runs | end | after_end
  "night": "2026-11-23",
  "dusk": "2026-11-23T16:58:00Z",
  "dawn": "2026-11-24T06:31:00Z",
  "paused_since": null,            // when the night's run paused for safety
  "run_id": "run-6f1c0e2a…",       // the run the schedule started, while it is active
  "cameras_given_up": [ "main-cam" ],
  "outputs_left_on": [
    { "switch_id": "ppba", "output": "Quad 12V Output", "reason": "main-cam's cooler is running" }
  ]
}
```

`phase` is `off` without a `night` block, and the other fields are then
absent. `night`, `dusk` and `dawn` are `null` until the schedule knows
its night, from the `night.json` the last process left or from `rp`'s
twilight. `paused_since` is `null` while the night's run is not paused
for safety ([Sessions](#sessions)).

### Errors

- **`rp` unreachable.** A step whose call fails at the request level
  is retried, backing off from 1 s to 30 s, until the phase's deadline:
  a start's steps until dawn, an end's until the next dusk.
- **A tool error** at a step is logged at `warn!`, and the night goes
  on. A `power_up` refused as a whole leaves the session without its
  runs, and it ends. A power map `rp` cannot read leaves every output as
  it is, and is logged at `warn!`.
- **The lease.** An acquire at a session's start that `rp` refuses is
  tried again every minute until dawn. A call refused because the lease is not held
  sends the night to take it again; a re-acquire `rp` refuses, or a
  lease an operator released, ends the night
  ([The night's lease](#the-nights-lease)).
- **`get_twilight` answered with a tool error** (`rp` has no site
  configured, for one): the schedule logs it at `warn!` once, asks again
  every hour, and runs no dusk and no dawn it does not already know
  until an answer comes. A dawn `night.json` holds for the night in
  progress still runs at its time. A request-level failure of the
  call is retried like any other step. A window lacking an end skips the
  night.

### Not in this stage

A route that skips a night or ends one early, a `ui-htmx` view of the
schedule, nights that differ by weekday, dew-heater levels other than
on and off, and a margin before dawn inside which no session starts,
rather than powering the rig up and cooling it for minutes of
imaging. Until the first lands, an operator ends a night's power cycle
by removing the `night` block, which takes effect at the service's next
start.

## Validation

Three layers, all sharing one implementation:

1. **Schema validation** — the document against the rules published in
   `schema/workflow-v1.schema.json`: structure, discriminant keys, unknown
   keys, reserved names (`_`-prefixed parameters, `session._*` writes,
   a `lease_id` tool argument, which the engine passes:
   [The run's lease](#the-runs-lease)),
   unique trigger `id`s / `once` keys, loop-bound requirements,
   expression fields parse-checked (including the namespace-scope rule
   above), `$expr` placement, non-overlapping `set` keys, and duration
   fields checked against the published surface form **and** humantime
   (humantime alone is looser — it accepts `1day` / `1 h`, which the
   published pattern rejects; the document format is their intersection)
   **and** capped at 24 hours — a session is a single night, so a longer
   poll interval, timeout, backoff, or cooldown is an authoring error,
   and the cap demotes overflow in the engine's deadline adds from an
   input-reachable panic to a `checked_add` defense-in-depth arm (the
   monotonic clock reading itself stays outside the cap's reach).
   Implementation note: layer 1 is a hand-rolled validation walk
   (`src/document/validate.rs`) that doubles as the typed-model builder
   (parse-don't-validate) and reports **all** findings in one pass with
   exact JSON-Pointer locations and targeted messages (raw JSON-Schema
   `oneOf` output cannot name a misspelled key or produce the `script`
   reservation error). The published schema remains the external
   contract: an agreement suite enforces that everything the walk accepts
   passes the schema — the walk is only ever *stronger*, where JSON
   Schema cannot express a rule.
2. **Catalog validation** (requires `rp`) — every `tool` node's name exists
   in `tools/list`; literal args type-check against the tool's parameter
   schema; required tool parameters are present (as literal or `$expr`);
   `$expr` argument types are checked at runtime when the call is made.
   Poll-trigger tools validate the same way. When a tool's schema pins
   `additionalProperties: false`, every argument **name** (literal or
   `$expr`) must be a declared property — a misspelled argument must not
   silently travel to the tool. A top-level `oneOf` whose branches are
   **presence-only** (each object carrying nothing but a `required` name
   list) is the addressing-alternatives contract rp's train-addressable
   tools publish (`camera_id` or `train_id`, …): exactly one branch must
   be fully present among the call's argument names — literal or `$expr`
   — and the combinator is excluded from the literal-value check, which
   could not see `$expr` names. Value-constraining `oneOf`s are not
   touched. Implementation
   (`src/document/catalog.rs`): literal values are checked with a real
   JSON-Schema validator against the tool's input schema (top-level
   `required` / `additionalProperties` stripped — those two are enforced
   separately so they see `$expr` arguments too); nested constraints
   inside a literal value (types, nested `required`, ranges) apply in
   full, and issue pointers extend into the literal
   (`…/args/target/ra_hours`). An object argument with `$expr` members
   is checked as the object of its literal members alone: those meet
   their properties' constraints in full, and a nested `required` counts the
   `$expr` members' names as present, and a nested
   `additionalProperties: false` requires every member name, literal or
   `$expr`, to be a declared property, as the top level does, so
   `center: { "ra": { "$expr": … }, … }` is not refused for an `ra` that
   is not a number.
3. **Parameter validation** — the `POST /runs` body's `params` against
   the document's declarations.

`POST /validate` with `{ "document": { … } }` (or `{ "workflow": "<name>" }`
— exactly one) runs layers 1–2 and returns `200` with a report — the hook
for CI on shared workflow repositories, the future UI, and LLM authoring
loops:

```jsonc
{
  "valid": false,
  "errors": [ { "pointer": "/root/args/gain", "message": "…" } ],
  "catalog_validation": "checked"   // or "skipped: <reason>"
}
```

Each error is
`{ "pointer": "<RFC 6901 JSON Pointer>", "message": "…" }`, plus
`"expr_span": { "start": …, "end": … }` (byte offsets into the expression
string at that location) when the finding is inside an expression. Standalone `/validate` reaches `rp` through the
configured `mcp_server_url`; when that is unset or `rp` is unreachable, it
runs layer 1 only and says so in `catalog_validation` (`"skipped: no
mcp_server_url configured"` / `"skipped: rp unreachable (…)"`; schema
failures and workflows that cannot be loaded also skip the catalog check,
each under its own label). `4xx` is reserved for a malformed
*request* (neither/both input forms, invalid JSON).
`POST /runs` runs all three layers before
executing: validation failures return `400` with
`{ "error": "…", "issues": [ … ] }`, an unreachable `rp` returns `502`,
and only a fully validated run is accepted. A `session_id`
that could traverse outside `state_dir` (path separators, `..`) is
rejected — it names the blackboard file.

## Configuration

`session-runner`'s own config file (via `rusty-photon-config` conventions):

```jsonc
{
  "server": {
    "port": 11171,
    "bind_address": "0.0.0.0",
    "tls": null,
    "auth": null
  },
  "workflows_dir": "/usr/share/rusty-photon/session-runner/workflows",
  "state_dir": "/var/lib/rusty-photon/session-runner",
  "mcp_server_url": "http://localhost:11115/mcp",   // rp's MCP endpoint: runs + standalone /validate
  "events_url": null,           // override; default derives from mcp_server_url origin
  "service_auth": null,         // optional { "username", "password" } presented to rp
  "ca_cert": null,              // optional PEM CA path for a TLS-enabled rp
  "rp_outage_grace": "10m",     // reconnect window before a paused run fails
  "safety_poll_interval": "10s",// get_safety_status cadence: safety waits
  "resume_on_start": true,      // resume run manifests left by a previous process
  "night": null                 // the night schedule; null runs no night (§ Night Schedule)
}
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `server` | object | `{ "port": 11171 }` | The HTTP server for `/runs`, `/night`, `/validate`, `/health` |
| `workflows_dir` | path | required | Directory of workflow documents. Every package installs the first-party documents in a directory of their own, which this may name (§ Example Documents) |
| `state_dir` | path | required | Blackboard + run-manifest persistence directory, and the night schedule's `night.json` |
| `mcp_server_url` | string or null | null | `rp`'s MCP endpoint — every `POST /runs` run and standalone `/validate` use it (a run cannot start without it). Doctor `--fix` moves it to `https://` once `rp` serves TLS ([doctor.md](doctor.md) §Client-target joins) |
| `events_url` | string or null | null | Explicit SSE endpoint; null derives `<mcp origin>/api/events/subscribe`. When set, doctor judges and fixes it as it does `mcp_server_url` |
| `rp_outage_grace` | duration | `"10m"` | How long a paused run keeps reconnecting after `rp` becomes unreachable before it fails (§ Safety Behavior). Startup self-resume waits unbounded |
| `safety_poll_interval` | duration | `"10s"` | `get_safety_status` cadence while a run waits for safe conditions, and while a session's start waits for them; a `safety_changed` event wakes each sooner |
| `resume_on_start` | bool | `true` | Resume every run manifest in `state_dir` on startup (§ Runs → Self-resume on startup) |
| `night` | object or null | null | The night schedule: dusk and dawn offsets, the settle and warm-up times, and the runs in order (§ Night Schedule → `night` configuration). Null schedules nothing |
| `service_auth` | object or null | null | HTTP Basic credentials presented to `rp` — MCP calls and the event stream alike. The observatory credential; doctor `--fix` wires it (see [doctor.md](doctor.md) §Provisioning) |
| `ca_cert` | string or null | null | PEM CA path used to trust a TLS-enabled `rp` for the same connections |

The `server` block is the shared `ServerConfig` from
`crates/rusty-photon-server-config`: `port`, `bind_address`
(default `0.0.0.0`), and optional `tls`/`auth`. Absent `tls`/`auth` means
plain, unauthenticated HTTP.

`service_auth` / `ca_cert` apply to session-runner **as a client of rp**
— every MCP connection to the configured `mcp_server_url` and the
derived events subscription. The MCP client is
built through the shared `rp-mcp-client` crate, which
enforces the credentials-only-over-verified-HTTPS policy: `service_auth`
rides an `https://` URL verified against `ca_cert` when it is set and
against the platform roots when it is not — an ACME install's trust,
where no `ca_cert` is written
([ADR-027](../decisions/027-mcp-credentials-ride-https-verified-by-pin-or-platform-roots.md)).
On a non-HTTPS URL it is **not sent** — the client connects
unauthenticated and logs a loud warning, so plaintext credentials never
travel over cleartext. A `ca_cert` that cannot be loaded withholds the
credential from the events subscription, which falls back to default
trust.

Unknown configuration keys are rejected at load — a misspelled field must
not silently fall back to a default. CLI: `--config <path>` (default: the
platform config directory, e.g.
`~/.config/rusty-photon/session-runner.json` on Linux,
`%PROGRAMDATA%\rusty-photon\session-runner.json` on Windows), `--port` (overrides the
file's `server.port`; `--port 0` binds an ephemeral port, printed at startup),
`--bind-address` (overrides the file's `server.bind_address`), `--log-level`.

`session-runner doctor [--config <file>] [--json]` diagnoses the config
read-only and judges it as a start does: the typed load, then the
`night` block's checks, which read the documents its runs name
(§ Night Schedule → `night` configuration) — [doctor.md § Per-service
doctors](doctor.md). Its `config.full-shape` check fails exactly the
files a start refuses, naming the field. Central doctor runs it for an
installed unit that is not active.

The config file is **operator-provided, never self-created**:
`workflows_dir` and `state_dir` are required with no usable defaults, so
— unlike the services that bootstrap via
`rusty_photon_config::resolve_and_init` — session-runner deliberately
writes no default scaffold on first start, and refuses to start until
the file exists. Run by the Windows SCM without the file, the service
stops at once with exit code 0, which the failure actions leave alone
(`ServiceRunner::condition_path_exists`;
[ADR-025](../decisions/025-config-gated-services-gate-themselves-on-windows.md)).

## Example Documents

Shipped first-party documents live in `services/session-runner/workflows/`,
and every package of `session-runner` installs each of them with its
binary:

| Package | Directory |
|---------|-----------|
| `.deb`, `.rpm` | `/usr/share/rusty-photon/session-runner/workflows` |
| Windows suite MSI | `%ProgramFiles%\rusty-photon\workflows` |
| Homebrew formula | `$(brew --prefix)/share/rusty-photon/session-runner/workflows` |

The macOS tarball carries them in `workflows/`, beside the binary. A
config whose `workflows_dir` names the package's directory runs the
installed build's documents: an upgrade replaces them with the binary,
so each document matches the engine and the `rp` catalog it was
released with. The directory belongs to the package, which replaces and
removes what it installed there, so an operator's own documents live in
a directory of their own and are named by absolute path, in a
`POST /runs` body and in the night's `runs` alike. A config whose
`workflows_dir` is a directory of its own holds copies of the shipped
documents it runs, which its operator keeps matched to the installed
build.

A document's parameters bind the config that names it. A night's
`runs` bind their `params` to their documents when the config loads,
and a parameter the document no longer declares, or a required one the
config leaves out, fails the start, naming the field (§ Night Schedule
→ `night` configuration). So an upgrade whose shipped document renames,
drops or adds a required parameter fails every start of the service
after it, until the config's `params` match the new document; the
`doctor` subcommand names the field, as it names every field a start
refuses.

Panel flats are `night_flats.json`'s, an end run that asks `rp` which
flats the session's lights still need and takes them with one
`take_flats` call per binning and set of camera settings. The exposure
time and panel brightness that hit the target are learned once and kept
per train, filter, binning and settings in the provider's store, state
a document cannot carry across nights, so the document holds none of
it. The tool contracts are in
[`calibrator-flats.md`](calibrator-flats.md).

### `deep_sky.json` (the night-cycle document)

The classic deep-sky session as a shipped first-party document: startup
(open the imaging train's cover, `start_cooldown` — rp cools the camera to its
dark-library rung in the background while the run carries on) → a
dispatch loop (`get_next_target` → while it names no target, stop
guiding if active, park and close the imaging train's cover, once,
then wait `no_target_wait` and ask again, or, while its targets cross
the meridian, wait where the mount is → at the first pass that
names a target after that, open the cover again → `set_filter`
whenever the recommended filter differs from the one the run last set,
which a resume forgets,
then `focus_train` when focus is on and the pass keeps its target →
optional `dither` when the pass keeps its target and `dither_every`
frames or `dither_interval` of exposure have gathered since the last one →
acquire on a target change, or after the guider stopped its run by
itself: stop guiding if active, unpark and start tracking unless the
mount is known unparked, slew → optional `move_rotator` to the pass's
effective position angle → optional `focus_train` → optional
`center_on_target` → optional `start_guiding`
(an acquisition that fails takes no frame and the next pass acquires
again; a second in a row fails the run) →
while rp's cooldown is still running, a 10 s wait in the frame's place
(**The light frames wait for the cooler**, below) →
one `capture` per pass (carrying the pass's `target` and
`frame_type: Light`, so the frame lands in the target's own directory
and counts toward its goals — rp.md § Progress derivation — and
answering at download, so the next exposure starts while `rp` writes,
measures and, when centering is on, plate-solves the frame) →
`record_exposure`, re-asking the planner after every frame, and
re-centring at the next pass that keeps the target once a frame's
pointing has drifted past `recenter_arcsec`) →
shutdown (stop guiding, optional `park`). The startup, the dispatch
loop and the shutdown sit in a `try` whose `finally` calls
`start_warmup` outside a night, so the camera ramps warm however the run
ends — completed, failed (at its startup too), stopped, or terminated
for safety — and then closes the imaging train's cover, inside a night
as outside one (**The run's end closes the cover**, below). A run the
night starts is given the night's date in its `night`
parameter (default `""`) and leaves the camera cooling, since the
session's end warms it after its end runs, the night's panel flats
among them ([A night](#a-night), steps 6 and 7).

The document is **train-addressed**: it takes a single required
`train_id` (the imaging train) and threads it to `capture`,
`set_filter`, `center_on_target`, and `focus_train` — rp resolves the
train's camera, sole filter wheel, and terminal focuser
(rp.md § Optical Trains). Every focus of the imaging train goes
through `focus-model`'s `focus_train`, which `rp` proxies
([focus-model.md](focus-model.md)): the provider sizes the sweep from
the train's optics, or from its `trains.<id>` block in
`focus-model.json`, and predicts where it starts. The document carries
no step sizes or sweep exposures. It needs `focus-model` registered
with `rp` on every rig that runs it. A run's catalog check (§ Catalog
validation) names every `tool` node, `focus_train` included, so without
the provider `POST /runs` is refused even with `focus: false`. The
target's filter is already in the path when `focus_train` runs
(`set_filter` comes first in the pass), so the provider focuses that
filter and starts from its stored offset. The document takes no device
ids and no sweep geometry (rp's tools keep device-id addressing for
direct callers), and names no lease: the engine passes the run's lease,
the night's or the run's own, on every call that takes one,
`focus_train` and `start_guiding` among them
([The run's lease](#the-runs-lease)). `focus_min_area` / `focus_max_area`
are parameters because they are **measurement policy**, not
sweep geometry: the `measure` each light frame's `capture` carries
while the HFR rules are on requires them (rp.md § `measure_basic`
Contract — callers own that policy).

**An acquisition focuses before it centres.** The focuser starts a
night where the last focus left it, at the previous dawn's
temperature, and a dusk several degrees warmer leaves the stars
blurred; `center_on_target` plate-solves its frames, finds no
solution in blurred stars (or a false one in hot pixels), and two
failed acquisitions in a row end the run before its first frame. The
slew already puts the target's field in view, which is all a sweep
needs, so the acquisition focuses first and its centring solves sharp
stars. The re-centring after a meridian flip re-centres, rotates, then
focuses: the focus it follows is from the same night.

**Centring frames take the train's centring settings.** Every
`center_on_target` the document makes, and every re-centre `center`
asks the provider for, names the imaging train, so its frames go
through the filter and camera settings of that train's `centering`
block in `rp`'s config (rp.md § Optical Trains): a broadband filter in
a high-gain mode solves in seconds, where the goal's narrowband filter,
or the low-gain mode a flat run leaves on the camera, often does not.
`rp` puts the wheel back on the filter it found before a call that
is not cancelled answers, so `session.current_filter` still names the
filter in the wheel; a cancelled call answers at once and puts the
wheel back after it, while the run pauses. A put-back that fails fails the call, and a catch cannot tell
that failure from another, so after any failed centring — the
acquisition's, a re-centre's, or a guide refocus's — the document sets
the filter it remembers again; when that fails too it forgets the
filter, and the next pass sets it as a filter change. A light frame
whose goal names its camera settings is captured in them; a setting
the goal leaves unset is the one the centring left.

**A filter change refocuses.** `focus-model`'s per-filter offsets reach
the focuser only through a focus run: they place where the sweep
starts ([focus-model.md § The predicted
start](focus-model.md#the-predicted-start)), and `rp`'s `set_filter`
moves no focuser. A pass that changes filter on a target change, or
with `session.reacquire` set, is focused by its acquisition, after the
slew and before the centring. A pass that changes filter and keeps its target —
the planner rotating the plan when a goal is met, Red after Luminance —
runs `focus_train` on the imaging train right after `set_filter`, when
`focus` is on, before the pass's frame. Without it the frames after
the change are taken at the previous filter's focus until a refocus
rule fires, and the HFR rule cannot fire on them at all: the first
light frame through the new filter is its baseline, so a frame taken
out of focus would be the measure the later ones are held against. The provider starts the sweep from the new filter's offset, so the sweep
is centred where the offset puts focus. The focus runs with
`session.imaging` false, as an acquisition's does: the probe readings
taken during the sweep reach the trigger overlay at the safe point
right after the call, before the focus records its temperature, and
the temperature rule would judge them against the previous filter's
focus and start another sweep; the pass sets it true again before its
frame. The sweep's own frames wake no rule either way: the frame rules
read only the imaging train's light frames. The call is the refocus rules': `center` when centering is on, with the committed target; the
focus recorded in `session.last_focus_hfr` and
`session.last_focus_temperature` and `session.baseline_hfr` cleared;
`session.frames_since_focus` back to zero; and a failure logged, the
frame taken at the current focus. The HFR rule holds the new
filter's frames against the first of them either way: the baseline
belongs to one filter (`record-hfr-baseline`, below).

**A frame count refocuses.** With `focus` on and `refocus_every`
above zero (`0`, the default, turns it off), a pass that keeps its
target runs `focus_train` on the imaging train before its frame once
`session.frames_since_focus` has reached `refocus_every`. The count
is the capture loop's own, the light frames taken since the last
focus: each adds one in a `set` just before its `capture`, and every
focus of the imaging train puts it back to zero. So the focus falls
between the `refocus_every`-th frame taken since the last focus and
the next frame, and a run whose last frame brings the count due ends
with no sweep. A rule's focus — the HFR, temperature or flip rule's —
runs at a safe point after a frame's `capture` has answered, where
the frame was already counted, so the frame, taken before the focus,
is not counted since it, and at a `refocus_every` of 1 the next frame
is taken before a frame-count sweep. Only a rule's focus at the one
safe point between the count's `set` and the `capture` that follows
it counts no frame taken at it; the refocus after such a focus comes
one frame late, never early. The step comes after the
filter change and its focus, which put the count back to zero, so a
pass that changes filter sweeps once for both, and before a due
re-centre; a pass that changes target or acquires again skips it,
since its acquisition focuses. The pass reads the count rather than
a trigger on `rp`'s `exposure_complete`, because `rp` emits that
event after the frame's write, which ends while the pass's own calls
run or while the next frame exposes: a rule on it would read the
count before its frame was counted or after, and a focus due on the
run's last frames would run after the last frame, or not at all. The
focus runs with `session.imaging` false, as the focus after a filter
change does, and the pass sets it true again before its frame; the
call, what it records and a failure are that focus's, the count back
to zero either way.

Rotation is adopted behind the `rotate` parameter (default `false`,
for rigs with a rotator in the imaging train): the document passes its
`train_id` to `get_next_target`, which resolves the effective position
angle (target value → the train's `default_position_angle_degrees` →
`0.0` north-up; rp.md § Target Store → Position angle) and returns it
as `position_angle_degrees`. The dispatch loop threads that value
through the blackboard (`session.pass_position_angle`, committed to
`session.target_position_angle` on acquisition), and when `rotate` is
enabled, acquisition issues a train-addressed `move_rotator` to that
sky angle after the slew, before focus, centring and guiding, and the
re-centring after a meridian flip issues it after the re-centre,
before focus and guiding (rotation changes every train's field, so it
precedes anything that depends on the frame; an acquisition's
centring after it also takes out any pointing shift the rotation
causes). A failed rotator move is logged, not fatal — framing degrades,
the night continues (tenet: robustness); with `rotate` off nothing
moves and the angle is display/config reality only (rotator-less
rigs).

Guiding is adopted behind the `guide` parameter (default `false`):
when enabled, acquisition stops any active guiding before the slew
and starts guiding (3 attempts, 30 s backoff) after focus and
centring — an acquisition that cannot guide takes no frame, and a second
in a row fails the run (**A failed acquisition is tried once more**,
below), instead of capturing trailed frames all night. A guided run
dithers on a count of frames, on an interval of exposure, or on both
(**Dithering counts frames, exposure, or both**, below). Shutdown
and a target-less wait stop guiding before their park the same way;
around a meridian flip `rp`
stops guiding itself, and the flip trigger starts it again after.
Failed stops are logged, not fatal — and `session.guiding` clears only
on a **successful** stop, so the blackboard never claims a stopped
loop the guider still runs and the next handshake point retries the
stop. A run started outside a night with `guide` on leases `rp`'s
guiding train beside its imaging train
([The run's lease](#the-runs-lease)).

**Dithering counts frames, exposure, or both.** With `guide` on, two
parameters say when a dither is due, and both are off by default:

| Parameter | Type | Default | A dither is due once |
|-----------|------|---------|----------------------|
| `dither_every` | integer | `0` = off | this many light frames have been taken since the last dither |
| `dither_interval` | duration | `"0s"` = off | the light frames taken since the last dither add up to this much exposure |

With both set, whichever comes due first makes the dither, and the
dither starts both measures again.

**A dither belongs to the frame after it.** A pass dithers ahead of its
frame, and only once `rp`'s planner has kept its target. A dither moves
the mount and waits about half a minute for the guiding to settle, all
of it for the next frame of the same target; made after a frame, it
would run before the pass that knows whether such a frame comes. So no
dither runs ahead of another target's slew, a target-less wait's park or
the session's end, and none follows the run's last frame.

The dither comes after the pass's filter change and its focus, and after
a frame-count refocus. It comes before the pass looks at what is due
otherwise, an acquisition or a re-centre, since its settle is long enough
for either to fall due while it runs, and what falls due then is
answered before the frame:

- The solve of the frame before the dither ends while the dither
  settles, about 20 s after that frame, and can show a drift. The pass
  then re-centres after the dither, whose move is wasted. The document
  does not wait for the solve before it dithers: that would add about
  20 s to every dither, to save half a minute on the few that a drift
  follows.
- The guider can stop its run by itself. When `rp`'s `guide_stopped` has
  come by the end of the dither, the pass acquires the target again
  rather than expose unguided.
- A meridian flip can fall due, which `flip-when-due` answers at the safe
  point after the dither. The pass sets `session.imaging` true before it
  dithers, so the rule's gate also lets the flip through on a pass that
  has just focused.

A pass that already knows an acquisition or a re-centre is due skips its
dither.

The interval suits a plan whose sub length changes through the night, as
a time goal's does: `rp`'s planner changes its subs with the sky
([rp.md § The Sub Length](rp.md#the-sub-length)). `dither_every` and
`refocus_every` count frames whatever their length, so on such a goal the
time between two of their dithers or refocuses changes with the sub. A
change of sub gives the HFR rule a new baseline, as any change of
exposure does. A
dither costs the same half minute whatever the sub, so a count that
suits 12-minute subs spends nearly a fifth of a night of 1-minute subs
dithering; `dither_interval: "10m"` dithers after ten 1-minute subs, or
after two 5-minute ones. The dither follows the frame that reaches the
interval, so subs that do not divide it space the dithers a little
wider: 4-minute subs dither every 12 minutes. The excess is not carried
into the next interval. A sub as long as the interval, or longer,
dithers after every frame. The sum is compared with the interval to the
millisecond, so subs that add up to it reach it.

The interval adds up exposure (`session.exposure_since_dither`, in
seconds, from each pass's own sub length), not time on the clock. Dithers
exist to spread the frames of a stack over the sensor, so their number
should follow the integration they are to serve. Clock time also runs
through safety pauses, waits for a target, focuses and acquisitions,
none of which adds a frame to spread, and a dither after them would be
early. The sum also needs no clock reading, which the expression
language offers only as the time left until a given moment
([Expressions](#expressions)).

What starts the two measures again, always together:

- **A dither**, a failed one included. The dither amount is rig geometry
  and comes from rp's `guiding.dither_pixels` config, not a parameter. A
  failed dither is logged, not fatal, and the next one comes a full
  count or interval later rather than after every frame.
- **A drift re-centre**, which stands for the next dither (**Drift
  re-centres**, below).
- **An acquisition**: another target's, the same target's after the
  guider stopped, or a resume's. The frames before it belong to another
  target's stack, or were taken before a slew and a centring that leave
  the field on other pixels, so it stands for a dither too.
- **An acknowledged meridian flip**, which turns the field over on the
  sensor. One that does not complete ends in an acquisition.

Nothing else does: a focus run carries both measures on, a guide
refocus's with its re-centring included.

Each pass counts its frame just before the `capture`, as
`session.frames_since_focus` does (**A frame count refocuses**, above):
a flip runs at a safe point after a frame's `capture` has answered,
where the frame was already counted, so the frame, taken before the
flip, is not counted since it.

**A target-less wait parks; an acquisition unparks.** A pass that the
planner answers with no target, for any reason but `end_of_session`
and `meridian_crossing` (`wait_for_twilight`, `all_below_min_altitude`,
`moon_avoidance`, `haze_hold`, `no_targets_configured`), sets `session.imaging` false, and, unless the document
has already parked the mount: stops guiding when it is on, as before an
acquisition's slew, nulls `session.target_name` and parks. It then waits
`no_target_wait` (a parameter, default `5m`) and asks again. Left
unparked, the mount would go on tracking the last target as it sinks,
below the horizon if the night allowed it, with the guider chasing
stars it no longer has: the guide-run rules are not gated on
`session.imaging` (**Triggers**, below), so `guide_star_lost` would go
on selecting stars where the mount points. A wait that spans several
passes parks once.

Each wait is one pass of the dispatch loop, whose `max_iterations` is
20 000, so `no_target_wait` must be at least 10 seconds: a run that
names less fails at its start, before anything moves. At 10 seconds a
14-hour night spent waiting takes 5 040 passes, a quarter of the
loop's; a wait of a second or less could run the loop out before the
night ends, and the run would shut down as though its session were
over.

The document keeps what it knows of the mount in `session.parked`:
`true` once its park has succeeded, `false` once its unpark has, and
`null` (unknown) at every start — a resume's included, since `rp`'s
unsafe transition parks the mount and a crash leaves it wherever it
was — while a park it asked for has not succeeded, after a
meridian flip that did not complete, which `rp` may have parked the
mount for (`flip-when-due`, below), and after a failed acquisition,
whose mount may have parked itself or stopped tracking (**A failed
acquisition is tried once more**, below). The start opens
the cover and starts the cooldown but does not unpark: an acquisition
is the one step that unparks, and it unparks the mount and turns
tracking on (`unpark`, `set_tracking`)
unless `session.parked` is `false`, right before its slew. So a run the
night starts at civil dusk waits parked until the planner's
`wait_for_twilight` turns into a target, a run that starts after dawn
ends on `end_of_session` without unparking, and a target the planner
recommends again after a wait is acquired in full — unpark, slew,
rotate, focus, centre, start guiding — since the mount has left it.
`unpark` is gated: while `rp`'s unsafe spell lasts it meets the safety
gate and the run pauses until the spell ends (§ Safety Behavior).

A park that fails — the mount does not answer, the park times out — is
logged and leaves `session.parked` `null`, and the run waits as
planned: the next target-less pass parks again, and the next
acquisition unparks and turns tracking on before its slew. A park that
times out may not have stopped: `rp`'s `park` does not abort on its
deadline ([rp.md § Built-in Tools](rp.md#built-in-tools)), and the
mount can still be moving to its park when that unpark comes. A driver
that refuses an unpark during a park of its own, as `ap-mount` does
([ap-mount.md § Unpark](ap-mount.md#unpark)), then fails the
acquisition, and the next pass makes it again at once (**A failed
acquisition is tried once more**, below): a second refusal fails the
run, whose `finally` warms the camera. `rp`'s deadline is twice a
full-axis traverse, so a park still moving past it, and past the wait
after it, is a mount that is stuck rather than slow. A failed
`stop_guiding` is logged and the park goes on, `session.guiding` still
set, so the next acquisition stops guiding again. Shutdown's `park` (`park_on_finish`) is skipped when the wait
has parked the mount already.

**A crossing is waited out where the mount is.** `meridian_crossing`
says that every target `rp` could recommend would cross the meridian
while the run acquires it, on a mount that changes pier side
([rp.md § Decision Logic](rp.md#decision-logic-inside-get_next_target)
bullet 5). One is clear of the meridian within minutes: `rp`'s
`planner.acquisition_margin` and the 5 minutes behind the crossing, 10
in all unless configured. Parking for that would cost two slews and a
cover cycle, so the run does neither. The mount goes on tracking what it
tracked, guided if it was, or stays parked if it was, and the run asks
again after a minute, or after `no_target_wait` when that is less.

The pass sets `session.imaging` false and `session.awaiting_target`, as
any target-less pass does, so the guide rules stand down. A guider that
stops during the wait therefore goes unnoticed, and the target of the
last frame must not be imaged again as though it were still guided: the
pass nulls `session.target_name`, so whatever `rp` names next is
acquired, that target too. The exception is a target the run was about
to acquire again (`session.reacquire`). It is acquired in any case, so
the run goes on naming it, and `rp` keeps other targets from taking its
place while it can. A flip that falls due during the wait is not
acknowledged: the acquisition that ends the wait slews the mount to the
side its target calls for, well inside the watch's `ack_timeout` (15
minutes unless configured).

**A target-less wait closes the cover; the next target opens it.** A
wait lasts as long as the planner has nothing, an hour or more while
the Moon holds every target back, and an open cover gathers dew and
dust all that time for frames nobody takes. A cover cycle costs about
12 s on a DSD FP2, against a `no_target_wait` of 5 minutes by default.
So a target-less pass,
for any of the reasons that park, closes the imaging train's cover
after its park: `close_cover` on the train, unless the document has
closed it already. `close_cover` is ungated, so it closes whatever the
weather, and a securing call, which passes every lease
([rp.md § Built-in Tools](rp.md#built-in-tools)). A wait that spans
several passes closes it once. A train with no cover calibrator, and a
panel with no cover (`session.cover_state` `'none'` or `'NotPresent'`),
close nothing. A close that fails is logged at `info` and the next
target-less pass closes again. The close does not wait on the park: a
failed park closes the cover all the same, and a park the next pass
makes again does not close it twice.

The first pass that names a target after the close opens the cover
again, as it begins, before its filter change and its acquisition, so
before anything slews, focuses or centres. It makes the start's cover
step again (**The cover opens at every start**, below): it reads
`get_train_info` and `get_cover_state` afresh and calls `open_cover`
unless the cover reads `Open` or `NotPresent`, retried three times
30 s apart, and a cover that still does not open fails the run before
the unpark, since every frame through it would be dark; a read that
fails gets one `open_cover`, whose failure is logged at `info`, and the
pass goes on. `open_cover` is gated, so a target that comes back while
`rp` reads unsafe pauses the run there, and the resume's start opens
the cover.

The document keeps what it did to the cover in `session.cover_closed`,
as it keeps the mount in `session.parked`: `false` once a start's or a
pass's cover step has run, `true` once the wait's close has succeeded,
and `null` at every start until its cover step runs, and while a close
or an open the document asked for has not succeeded, since a move that
fails may have taken the cover part of the way. A target-less pass closes the cover
unless the flag is `true`, and a pass that names a target opens it
unless the flag is `false`. A resume's start opens the cover whatever
the flag said, since `rp`'s unsafe transition closed it or a crash left
it wherever it was, and sets the flag `false`. No meridian flip falls
inside a wait: the flip rules are gated on `session.imaging`, which a
target-less pass clears.

**The run's end closes the cover.** The `finally` around the startup,
the dispatch loop and the shutdown closes the imaging train's cover
after its `start_warmup`, inside a night as outside one, however the
run ends: completed (at the frame budget or on `end_of_session`),
failed, stopped, or terminated for safety. A run started by
`POST /runs` outside a night leaves no cover open behind it, which no
night's end would close, and a night's run leaves its cover closed for
whatever comes after it: the night's next run opens it at its start,
and the session's end runs, panel flats among them, want it closed.
The close is skipped when the wait has closed the cover already
(`session.cover_closed` `true`) and for a train with no cover to close,
as the wait's is. It sits in a `try` whose `catch` logs a failure at
`info`: a `finally` that fails on the success path fails the run
(§ `try`), and a run that has taken its frames is not failed by a
cover. A run paused for safety runs no `finally`, and `rp`'s unsafe
transition has closed the cover already.

**The guide rules stand down for the wait.** A guider whose stop failed
goes on running against the parked mount: it loses its stars once the
mount stops tracking, and may stop its run by itself. Left to them, the
guide rules would answer that by restarting guiding where the parked
mount points, by walking the guide focus and re-centring on the target
that set, and by counting the acquisition after the wait as a
re-acquisition. So a target-less pass sets `session.awaiting_target`,
and a pass the planner names a target for clears it as the pass begins,
before its filter change and its acquisition. While it is set,
`reselect-on-star-lost` and `reacquire-on-guider-stop` do nothing (their
`while` gate), and `guide-af-on-degraded` puts its walk off to the next
start of guiding, as it does near a flip (**Triggers**, below), since
the guide-focus watch fires once per episode. The gate is this flag
and not `session.parked`: a safe point follows the `park` call, before
the `set` that records the park, and an event the park provokes — the
guider losing its stars as the mount moves away — is evaluated there.
A failed park leaves the flag set as well: the mount may still be
tracking the target that set, and there is nothing to guide on.

**And for shutdown.** Shutdown makes the same moves: it stops guiding,
going on when the stop fails, and parks when `park_on_finish` asks. So
it sets `session.shutting_down` as it begins, before its stop, and every
start clears it, so a run resumed after its shutdown had begun images
with the rules answering again. While it is set the three guide rules do
nothing: `reselect-on-star-lost` and `reacquire-on-guider-stop` by the
same `while` gate, and `guide-af-on-degraded` by a `while` gate of its
own, since after shutdown no start of guiding comes that a walk could be
put off to. A guider stop there neither asks for a re-acquisition nor,
at a session's last step, fails with the three-in-a-row stop a session
that has taken its frames. A guider whose stop failed at shutdown is
still running when the run ends; nothing in the document stops it
after that.

**A failed acquisition is tried once more.** An acquisition that
fails — its `unpark` or `set_tracking` refused, its `slew` short of
the target within `rp`'s deadline or refused by the driver, its
`center_on_target` unable to solve or to converge, its `start_guiding`
still failing after its three attempts — costs the pass its frame, not
the run. The acquisition's steps sit in a `try`, and its `catch`
handles only a failure of one of those five calls, which it knows by
their `id`s (`error.instruction_id`, § `try`); any other error, an
expression's among them, is raised again as it came. A trigger that
fails the session at a safe point between the calls —
`reacquire-on-guider-stop` at its count — fails it past the `catch`
(§ Triggers). The `catch` calls `abort_slew` after a failed
`slew` or `center_on_target`, so a mount still moving stops where it
is: `rp`'s `slew` aborts on its own deadline, but not when it loses
the mount's `Slewing` read, and an abort of a mount that has already
stopped fails, which the document logs at `debug` and passes over.
After a failed unpark or start of guiding the mount is not slewing,
and nothing is aborted. The `catch`
logs the target, the tool and its error at `warn` and nulls
`session.target_name`, and the pass takes no frame: what was left of
the acquisition and the capture are skipped. The next pass asks the
planner again, naming no current target, and makes the whole
acquisition again for what it recommends, the same target or another;
nulling the name makes it acquire even when the failed acquisition was
a re-acquisition of the target the run was imaging. It unparks and
turns tracking on again, since the `catch` sets `session.parked` to
`null`: a driver refuses a slew for a mount that parked itself or
stopped tracking, at a limit or after its power was cut, and an unpark
of an unparked mount is a no-op. After a failed start of guiding the
`catch` sets `session.guiding`, so the acquisition stops the guider,
which may still be running, before it slews. `rp` sizes the slew's deadline from
where the mount stopped, so a slew that ran out of time because it was
slow finishes on the second.

A second acquisition in a row that fails fails the run with its error,
after the same stop and a `warn` that says so: twice in a row is a
mount, a sky or a guider that the run cannot work with, not one target
it could not reach. A focus or a rotation that fails is logged and
fails no acquisition. The run's `finally` warms the camera, and a
night's session starts its next run, or ends when it has none left
([A night](#a-night)).
`session.failed_acquisitions` counts them: `1` after a failed
acquisition, back to `0` once an acquisition succeeds, as it commits
the target, and at a pass with no target and at a resume. The
acquisition after a wait or a pause is made under another sky, so a
failure before it says nothing of it, while a mount that cannot slew at
all still fails the two that follow it back to back.

A call that `rp` refuses or cancels for safety is not a failed
acquisition: the engine never hands a safety stop to a `catch`
(§ `try`), so the run pauses as it does at any gated call (§ Safety
Behavior), and an `rp` outage pauses it too. A re-centre is not an
acquisition: its failed `center_on_target` is logged, and a
`start_guiding` that fails there fails the run (**Drift re-centres**,
below).

**The light frames wait for the cooler.** `start_cooldown` answers at
once and the sensor takes minutes to settle, so the run acquires its
first target meanwhile: the slew, the focus and the centring do not
care how warm the sensor is. A light frame does. Taken before `rp`
holds a rung it matches no dark, and it counts toward its goal all the
same, so nothing would take it again. So a pass whose target is
acquired asks `get_cooling_status` for the imaging train
([rp.md § The cooler's state](rp.md#the-coolers-state-get_cooling_status))
before its frame, and while `state` is `cooling` it takes none: it
waits 10 s and the next pass asks the planner again. The hold is thus
made of ordinary passes. The planner may turn to another target, which
is acquired as ever, or end the session, and the imaging-loop rules
stand, `session.imaging` being true, so a meridian flip that falls due
is made and a guider that stops is answered. A pass that takes no frame
counts none: `session.frames_since_focus`, `session.frames_since_dither`
and `session.exposure_since_dither` stay as they are. Its wait stands
in for a frame in one count only: a guide run that outlasts it puts
`session.reacquisitions` back to zero, as a recorded frame does, or a
guider that stops now and then would end the run for want of frames the
hold itself keeps from being taken.

Any other state ends the hold, and the run asks no more until its next
start (`session.cooler_ready`): `rp` chooses a rung once, and holds it
until `start_warmup`.

- `holding`: the cooler is at the rung the frames will carry.
- `unmanaged`: the camera has no ladder, so there is nothing to wait
  for.
- `off`, and a `warming` some other caller started: the camera is not
  being cooled and no wait will change that. The run logs a `warn` and
  images uncooled, as `rp` leaves the night to do when no rung is
  reachable ([rp.md § Selection](rp.md#selection-start_cooldown), step
  4). Each frame records the temperature it was taken at.
- A status that cannot be read is logged at `warn` and holds nothing:
  the frame after it says more than another read would.

The hold has no limit of its own, because `rp` ends every cooldown pass:
`cooling.max_cooldown` bounds each rung. On an ordinary night it costs
nothing, since the night's start began the cooldown
([A night](#a-night), step 5) long before the sky was dark enough for a
target. It costs time in a run that starts on a warm camera under a dark
sky: after a roof that reopens, or after a power-up at night. Every
start asks afresh, a resume too, and a resume that finds the cooler at
its rung takes its first frame as soon as `rp` has adopted it.
`sky_flat.json` does not wait: twilight does not either, and its
exposures are too short for the dark current to matter.

**Drift re-centres.** Guiding holds a guide star where it is, not the
target where it should be. The field moves, and stays moved, when a
guide star is lost and selected again where the mount happens to point
(`reselect-on-star-lost`, below), when the guiding and imaging trains
flex against each other, or when the mount slips, and the dithers'
random walk wanders without bound. So with `centering` on and
`recenter_arcsec` (default `120`; `0` disables) above zero, every
light frame's `capture` names `solve`: `rp` plate-solves the frame
once it is written, while the next frame exposes, so the solve never
delays an exposure ([rp.md § Capture Tool
Details](rp.md#capture-tool-details), Solving the frame), and reports
the frame's offset from the target on `frame_solved`. The
`recenter-on-drift` rule (below) records it, and makes a re-centre due
when the offset exceeds `recenter_arcsec`.

The re-centre comes at the next pass that keeps its target, after its
filter change and the focus that follows one and after a frame-count
refocus, before its frame. A drift that shows while a pass dithers is
answered by that pass, after its dither. The re-centre
centres the way an acquisition does, without the slew: it clears
`session.recenter_due` and `session.drift_frame`, so one drift makes
one re-centre, then `session.imaging` false, `stop_guiding` when
guiding is on,
`center_on_target` on the committed target with the centering
parameters, and `start_guiding` when `guide` is on. The start makes 3
attempts 30 s apart, and a re-centre that cannot guide fails the run:
it is no acquisition, which the next pass would make again. Nothing rotates and nothing focuses: the drift moved
the field, not its angle or its focus. A pass that changes target, or
acquires again, centres in its acquisition, which clears the due
re-centre.

The re-centre stands for the next dither: the pass that finds it due
skips its dither, and the re-centre puts `session.frames_since_dither`
and `session.exposure_since_dither` back to zero. A refocus the same frame calls for runs at the safe
point where the drift rule reads the solve, ahead of the re-centre at
the next pass, so the two share one gap between frames. A meridian flip due there re-centres after itself
(`flip-when-due`, below), which clears the due re-centre, and a
re-centre that falls due close to a flip waits for it (**Close to a
flip, the flip's own work stands in**, below). A
`center_on_target` that fails is logged, guiding starts again where
the mount points, and the run goes on: the next frame that solves past
the threshold makes a re-centre due again. `session.report.recenters`
counts the re-centres for the run's `outcome`.

A frame that does not solve, a trailed one or one under a cloud, makes
no re-centre: it says nothing of where the mount points now. Its
`frame_solved` carries an `error` and no offset; `rp` logs it at
`warn!` and notes it with the frame, and the document passes it over.

The rule acts only on the solve of the newest light frame since the
last centring. Each pass records its frame's `document_id` in
`session.drift_frame` straight after its `capture`, and every
centring, an acquisition's, a flip's or a re-centre's, clears it
before it moves the mount.

- A frame's `frame_solved` comes one frame late, as its
  `frame_measured` does: `rp` solves frame N after N's write, while
  N+1 exposes. The overlay reads it at the safe point after N+1's
  `capture` answers, before that pass records its own frame, so the
  event is held while `session.drift_frame` still names N.
- The solve of a frame taken before a centring, finishing during or
  after it, names a frame the blackboard no longer holds.
- A camera whose frames are shorter than a solve outruns this: `rp`
  solves one frame per camera at a time and skips the frames written
  meanwhile, and a solve that ends after a later frame has been
  recorded is passed over. Such frames last seconds; the drift this
  rule bounds builds over frames of minutes.

`recenter_arcsec` must exceed `centering_tolerance_arcsec`. A centring
leaves the target up to its tolerance off, and a threshold at or under
it would make a re-centre due on the frames after the very centring
that converged. A run whose parameters break this, with centering on
and the rule enabled, fails at its start, before anything moves. The
default sits above the default tolerance (`60`) and above the dithers'
walk, which reaches about 30″ on rig2 in steps of 4–13″, so the
re-centre never fights the dithering.

**Close to a flip, the flip's own work stands in.** A meridian flip
re-centres the target and, with `focus` on, focuses the imaging train.
The same work made minutes before it is thrown away, and made as the
target crosses the meridian it can do harm: a slew to the target then
takes the mount over the pier, so `rp` ends a centring that needs one
([rp.md § `center_on_target` Contract](rp.md#center_on_target-contract)),
and a flip that comes due waits for a focus to finish. So a drift
re-centre and the imaging train's routine refocuses, the frame count's,
the HFR rule's and the temperature rule's, read `get_meridian_status`
first, and are put off when a flip is near: its
`time_to_flip_seconds` is above zero and at most
`imaging_flip_clearance` (a parameter in seconds, default `300`, room
for either to finish), or its `flip_state` is `due`.

What is put off stays due by its own measure, and the frame is taken:
`session.recenter_due` stays set, which keeps the dithers off too,
`session.frames_since_focus` keeps counting, and the HFR and
temperature baselines stand. The flip then clears all of them, or, when
it does not complete, the acquisition that follows it does. A
`time_to_flip_seconds` of `0` with no flip `due` puts nothing off: the
mount is past the meridian and `rp` is not about to flip it, since its
driver's flip point lies later or the watch is off, so no flip would
end the wait. A status that cannot be read is logged and puts nothing
off either.

An acquisition and the focus after a filter change are never put off,
since the pass has no frame to take without them.

Every `focus_train` the document makes — the acquisition's focus, the
focus after a filter change that keeps the target, the frame-count
refocus, the focus after a meridian flip, the two refocus rules of the
imaging train and `guide-af-on-degraded` —
passes `center` when `params.centering` is true: `{train_id, ra, dec,
duration, tolerance_arcsec, max_attempts}`, the imaging train, the
target (`session.pass_ra` / `session.pass_dec` during acquisition,
`session.target_ra` / `session.target_dec` once it is committed) and
the `centering_exposure_duration`, `centering_tolerance_arcsec` and
`centering_max_attempts` parameters, the arguments the document passes
`center_on_target`. The provider uses it only when it stopped guiding
for a sweep through the guide camera: it re-centres the target before
it starts guiding again, removing the drift of the unguided minutes
(focus-model.md § Tools). An imaging train's plan holds no such sweep,
so on its calls `center` goes unused. Each call sits under an
`if params.centering`, with and without the argument, since an
expression builds no object. Every `focus_train` also carries the
`lease_id` of the lease the night or the run holds, so the provider
runs the walk under it — its stop, re-centre and start of guiding
included — rather than taking a lease of its own
([The run's lease](#the-runs-lease), [The night's lease](#the-nights-lease)).
The full document lives in `workflows/deep_sky.json`; the shape:

```jsonc
{
  "root": { "sequence": [
    /* init: a recenter_arcsec at or under centering_tolerance_arcsec
       (centering on, the drift rule enabled) fails the run, and so does
       a no_target_wait under 10 s; counter defaults; session.parked = null, the mount's state unknown at
       every start, session.cover_closed = null, unknown until the
       start's cover step runs, session.cooler_ready =
       session.cooler_hold = false, and session.shutting_down = false;
       on a resume, null
       session.target_name and clear session.guiding so the loop
       re-acquires (unpark, re-slew, re-focus, re-center, re-start
       guiding) before the next frame, put
       session.failed_acquisitions back to 0, and forget
       session.current_filter so the first pass sets its filter */
    { "if": "has(params._recovery.reason)",
      "then": [ { "set": { "session.target_name": "null",
                           "session.imaging": "false",
                           "session.guiding": "false",
                           "session.current_filter": "''" } } ] },
    /* when focus is on and the session does not know it yet: ask
       get_train_info once for the imaging train's terminal focuser
       (session.focuser_id) — the probe whose temperature_changed the
       refocus-on-temperature trigger listens to; try-wrapped, a
       failure logs and leaves the temperature rule off until a
       resume re-runs this step and learns it */
    { "try": [
    /* read-cover / open-cover: get_train_info for the imaging train;
       when it names a cover calibrator, get_cover_state on the train,
       and open_cover on it, retried 3 × 30 s, unless the cover reads
       Open or NotPresent, and a failed run when it will not open; a
       read of the train or the cover that fails gets one open_cover,
       try-wrapped, its failure logged at info — a resume after rp's
       unsafe transition closed the cover opens it again; then
       session.cover_closed = false */
    /* start_cooldown — idempotent (a resume adopts the rung the
       cooler already holds), and answered at once: the light frames
       wait for its end; inside the try, so a start that fails
       warms the camera. The start does not unpark: an acquisition
       does */
    { "repeat": { "while": "session.session_over != true", "max_iterations": 20000 },
      "body": [
        { "tool": "get_next_target",
          "args": { "train_id": { "$expr": "params.train_id" },
                    "current_target": { "$expr": "session.target_name" },
                    "reacquire": { "$expr": "session.reacquire == true" },
                    "fallback_exposure": {
                      "filter": { "$expr": "params.filter" },
                      "duration": { "$expr": "params.exposure_duration" } } } },
        /* end_of_session → done; target == null → session.imaging =
           false, session.awaiting_target = true and
           session.failed_acquisitions = 0, then, for
           meridian_crossing: session.target_name = null unless
           session.reacquire is true, wait a minute, or
           params.no_target_wait when that is less, and re-ask; for
           any other reason, unless session.parked is true:
           session.target_name = null, stop_guiding if active (a
           failure logged), session.parked = null, park (a failure
           logged, session.parked left null), session.parked = true;
           then, unless session.cover_closed is true or
           session.cover_state is 'none' or 'NotPresent':
           session.cover_closed = null, close_cover on the imaging
           train (a failure logged, session.cover_closed left null),
           session.cover_closed = true;
           then wait params.no_target_wait and re-ask; otherwise:
           session.awaiting_target = false; unless session.cover_closed
           is false, the start's cover step again (get_train_info,
           get_cover_state, open_cover retried 3 × 30 s unless Open or
           NotPresent, a failed run when it will not open, one
           open_cover for a read that fails) between
           session.cover_closed = null and session.cover_closed =
           false; derive this pass's
           filter/duration from the plan's nested exposure object
           (result.exposure.filter / result.exposure.duration_secs,
           falling back to params.filter / params.exposure_duration when
           result.exposure is null), its binning and camera settings
           from the same object (result.exposure.binning / readout_mode
           / gain / offset, none when it is null), and its position
           angle from
           result.position_angle_degrees, set_filter
           (train-addressed, retried 3 × 30 s) when that differs from
           the filter the run last set (the planner rotates the plan as goals
           complete, so this fires mid-target too), then, when the
           pass keeps its target and focus is on, focus_train on the
           imaging train through the new filter; then, when the pass
           keeps its target, focus is on and
           session.frames_since_focus has reached
           params.refocus_every (> 0), focus_train on the imaging
           train with session.imaging false, unless
           get_meridian_status shows a flip within
           params.imaging_flip_clearance; then, when the pass
           keeps its target, params.guide is true, no re-centre is due
           and session.frames_since_dither has reached
           params.dither_every (> 0) or session.exposure_since_dither
           params.dither_interval (> 0s), session.imaging = true and a
           dither (a failure logged), both back to zero; on a target
           change or with session.reacquire set (cleared and counted
           as the acquisition begins, which also clears
           session.recenter_due and session.drift_frame and puts
           session.frames_since_dither and
           session.exposure_since_dither back to zero)
           stop_guiding if active, unpark and set_tracking unless
           session.parked is false (then session.parked = false), slew,
           move_rotator to the pass angle when params.rotate, focus,
           center, start_guiding when params.guide, commit
           session.target_* and session.imaging = true and
           session.failed_acquisitions = 0, then a
           put-off guide refocus when session.guide_refocus_due is
           set — all in a try whose catch, for a failure of the
           unpark, set_tracking, slew, center_on_target or
           start_guiding (known by its id; any other error is raised
           again), calls abort_slew after a failed slew or
           center_on_target (its own failure logged), then fails the
           run with the error when session.failed_acquisitions is
           already 1, and otherwise logs a warn and sets
           session.failed_acquisitions = 1, session.target_name =
           null, session.parked = null and, after a failed
           start_guiding, session.guiding = true, the pass taking no
           frame;
           a pass that keeps its target re-centres when
           session.recenter_due is set, unless get_meridian_status
           shows a flip within params.imaging_flip_clearance
           (clearing it and
           session.drift_frame, stop_guiding if active,
           center_on_target, start_guiding when params.guide,
           session.frames_since_dither and
           session.exposure_since_dither back to zero) and sets
           session.imaging = true (a target-less pass, the focus
           after a filter change and the frame-count refocus clear
           it); then, when session.target_name is the pass's target
           (not after a failed acquisition) and session.cooler_ready is
           not true, get_cooling_status on the imaging train (a failure
           logged at warn and read as no hold): `cooling` → log the
           hold once (session.cooler_hold), wait 10 s, put
           session.reacquisitions back to zero unless session.reacquire
           is set, and take no frame this pass; anything else → session.cooler_ready = true, a
           warn for `off` and `warming`; then, when
           session.target_name is the pass's target and
           session.cooler_ready is true, session.frames_since_focus + 1,
           session.frames_since_dither + 1, the pass duration added to
           session.exposure_since_dither, and one capture at the pass
           duration, binning and camera settings, answered at download and,
           while the HFR rules are on, measured by rp in the
           background, solved by rp in the background when centering
           is on and params.recenter_arcsec > 0, session.drift_frame =
           its document_id, record_exposure, the other counter
           updates (session.reacquisitions back to zero unless
           session.reacquire is set), ending when
           params.max_frames (> 0) is reached */ ] },
    /* shutdown: session.imaging = false and session.shutting_down =
       true, stop_guiding if active,
       park when params.park_on_finish and session.parked is not
       true */ ],
      "finally": [ { "if": "params.night == ''",
                     "then": [ { "tool": "start_warmup", "args": {} } ] },
                   /* close_cover on the imaging train unless
                      session.cover_closed is true or session.cover_state
                      is 'none' or 'NotPresent' (or not yet read);
                      try-wrapped, its failure logged at info */ ] } ] }
}
```

**The planner contract.** The document leaves four things to `rp`'s
planner (`rp.md` § Dynamic Planner) and keeps no copy of them:

- **The planner holds the current target; the document names it.**
  Every `get_next_target` passes `current_target:
  session.target_name`, the target the run last acquired: null before
  the first acquisition, after a target-less wait (but for a target the
  run was about to acquire again, **A crossing is waited out where the
  mount is**, above) and after a resume, each of which acquires again.
  It passes `reacquire` with it, true while `session.reacquire` is set,
  so `rp` knows that the run is about to acquire that target again.
  `rp` keeps that target while it stays in the transit tie band
  (rp.md § Decision Logic; with the Moon below the horizon, the band
  or the sky near the zenith), and breaks the tie only when it has to
  choose a new one: the current target left the band, sank below its
  floor or met its goal, or, with the Moon below the horizon, a target
  in the band or near the zenith has work that needs a darker sky. Two
  equally transiting targets with little progress therefore do not
  trade places after every frame, each trade a full acquisition (stop
  guiding, slew, focus, centre, start guiding). On a mount that reports
  a pier side `rp` also keeps it while the target that would take over
  is about to cross the meridian (`planner.meridian_hold`, rp.md
  § Decision Logic bullet 5), so the run acquires that target once it
  is clear of the meridian and does not flip it a frame or two later,
  and recommends no target that would cross the meridian while the run
  acquires it.
  Naming it also tells
  `rp` which target needs no
  acquisition: `rp` recommends no target that would sink below its
  floor before its next frame ends, and adds its
  `planner.acquisition_margin` to that window for every target but the
  current one, and for the current one when the run acquires it again or
  its next frame changes the
  filter, which the document follows with a focus. The pass that does
  more before its frame than `rp` can see is still judged by the frame
  alone: one that refocuses on `refocus_every`'s count, dithers or
  re-centres after a drift. A frame after such a pass can end below the
  target's floor.

- **The planner supplies the exposure plan; parameters are the
  fallback.** `get_next_target` returns a nested `exposure` object
  (`exposure.filter` / `exposure.duration_secs`) from the recommended
  target's next plan entry: its first *incomplete* one, or, under
  `rp`'s Moon avoidance, the incomplete one the Moon allows that needs
  the darkest sky (rp.md § Moon Avoidance). The duration
  is the frame's whatever the entry asks for, frames or an integration
  (rp.md § Goal forms), and the document reads neither. Every
  call passes the `filter` and `exposure_duration` parameters as
  `fallback_exposure`, the exposure the run takes for a target with
  no plan, so `rp` judges such a target by that filter's Moon rule.
  Every dispatch pass derives
  its own filter and duration from
  that object — converting `exposure.duration_secs` to a humantime
  string with the `humantime()` builtin — and falls back to the
  `exposure_duration` / `filter` parameters only when the target has
  **no plan** (`exposure` null). The same object carries the goal's
  binning and the camera settings the goal names
  (`exposure.binning`, `exposure.readout_mode`, `exposure.gain`,
  `exposure.offset`; rp.md § Goal camera settings), which the pass
  passes to its `capture` as they are, so each frame is taken at the
  binning and in the readout mode, gain and offset its goal counts it
  by; a setting the goal leaves unset reaches `capture` as `null`, and
  the camera keeps what it is at. A pass with no plan passes all four
  as `null`: `capture` takes its `1x1` default and leaves the camera's
  settings alone. A plan is authoritative for the
  whole exposure spec: an explicitly unfiltered entry images
  unfiltered rather than merging with the `filter` parameter — and
  "unfiltered" means the wheel is left untouched, so a plan that
  wants glass-free frames through a filter wheel names its clear
  slot (rp.md § Target Definition), which also keeps the
  `{filter}` token in each frame's filename truthful — and with it the
  progress the scan derives. The
  filter change is its own step *before* acquisition, gated on "does
  this pass's filter differ from the one the run last set"
  (`session.current_filter`; the document reads no wheel) — so it
  fires on a target switch **and**
  when the planner rotates within a plan (Red after the Luminance
  goal completes), and focus and centering always run through the
  filter the frame will use: an acquisition's focus after its slew,
  and on a change that keeps the target, a `focus_train` right after
  `set_filter` (**A filter change refocuses**, above). A resume forgets
  the filter the run set, so its first pass sets its filter even when
  it is the same one: while the run was down an operator's focus run,
  or another workflow on the train, may have turned the wheel, and
  the acquisition's focus and the frames would otherwise go through
  whatever filter it left, which a centring puts back. The
  `set_filter` is retried 3 × 30 s, so a wheel's passing fault — a
  move that timed out, a driver that answered late — costs a minute
  rather than the night. A pass whose filter names a wheel the train
  does not contain still fails the session loudly — the train-addressed
  `set_filter` errors on all three attempts, before the slew, since
  the target cannot be imaged as planned. `max_frames` (`0` = unbounded) is a run
  parameter.
- **Progress lives in `rp`, in the frames.** Each `capture` carries the
  pass's `target` and `frame_type: Light`, so the frame lands in the
  target's directory and `rp` derives per-goal progress from the files
  on every planner call (rp.md § Progress derivation) — that is what
  rotates plans, balances tied targets, and makes `end_of_session`
  reachable mid-night once every goal is met. A frame counts from the
  moment its `capture` answers, while `rp` is still writing it, so the
  pass after it is planned with it. After every light frame
  the document calls `record_exposure`, which reads that progress back
  and fails for a target the planner cannot see; it stores nothing, so
  the call sits in `try`/`catch`-log and its failure costs no frame.
  The blackboard keeps only the document's own budget
  (`session.total_frames`, mirrored to `session.report.total_frames`
  for the run's `outcome` payload) — `max_frames` is a session cap, not an
  integration goal. Derived progress survives a safety pause, an `rp`
  restart and a new session alike, so a resumed dispatch continues
  where the frames left off.
- **Dusk and dawn belong to the planner.** `get_next_target`
  recommends no target while the Sun is above `rp`'s
  `planner.max_sun_altitude_degrees` (−18° by default), however high a
  target stands (rp.md § Decision Logic), and distinguishes dusk from
  dawn by the Sun's trend: `end_of_session` when the sky is bright and
  the Sun is rising, `wait_for_twilight` when it is not yet dark and
  the Sun is descending. The document trusts the reason alone —
  `end_of_session` ends the session, `meridian_crossing` waits where the
  mount is, and any other target-less reason
  parks the mount, closes the cover, waits `no_target_wait` and re-asks
  (**A target-less wait parks**, above). So a run the night starts at the end of
  civil twilight waits for the dark, parked, rather than acquiring a
  target in twilight, and a run still imaging at dawn ends when the sky
  brightens past the limit. It keeps no frames-captured heuristic of
  its own: a document that read a twilight wait after sunrise as dusk
  would wait forever.

**The next exposure overlaps the last frame's write.** Each light
frame's `capture` names `answer_at: downloaded`, and, while the HFR
rules are on (`focus` true, `refocus_hfr_factor` > 0), `measure` with
the `focus_min_area` / `focus_max_area` policy (rp.md § Capture Tool
Details, Answering at download and Measuring the frame); an expression
builds no object, so the two shapes sit under an `if`. Both shapes
name `solve` when centering is on and `recenter_arcsec` is above zero
(**Drift re-centres**, above). The call answers
once the frame is downloaded, and the pass's own calls —
`record_exposure`, `get_next_target` — take a fraction of a second, so
the camera's next exposure starts while `rp` writes the frame,
measures it and solves it. On rig2's night of 2026-12-10, 5-minute
frames of 122 MB took 3.4–3.9 s from the exposure's end to the file on
disk, download included, and each HFR measurement 7–12 s, all with the
camera idle; only the download is left between frames. A pass with a
dither, a slew, a rotation, a focus or a re-centre due overlaps the
write as well: the write touches no camera, mount or focuser, and `rp`
frees the camera's slot and the motion gate at the download.

What the frame's events start usually comes one frame late. `rp`
emits the frame's `exposure_complete` after the write, and its
`frame_measured` and `frame_solved` once their lanes finish, while the
next frame is exposing unless the pass between them outlasts them — a
dither's settle, a focus after a filter change — and the overlay reads
them at the safe point after that frame's `capture` answers. A refocus
a frame's HFR calls for and a re-centre its drift calls for therefore
usually run after the next frame, which is taken at the old focus and
pointing; `session.frames_since_focus` counted that frame before its
`capture`, so the focus putting it back to zero leaves the frame out.
The frame count reads no event (**A frame count refocuses**, above). The HFR
rules take the events in whatever order they come: they hold a frame
only against a baseline recorded from a frame taken as the same
`frame` — target, filter, binning, readout mode, exposure and focuser position — so
a measurement that arrives after a focus which moved the focuser is
held against no frame taken after that focus, and the first frame
taken after it becomes the new baseline (the rules below). The run's
last frame is written after the tree has ended, and its events wake no
rule (§ Triggers). A frame `rp` fails to write fails a later capture
(rp.md § Capture Tool Details, Answering at download), which ends the
run as any failed capture does, its `finally` warming the camera, so a
full disk does not leave the night exposing frames that are never
saved.

**Triggers.** Nine reactive rules. The five imaging-loop rules are
gated `while session.imaging == true` so they stay silent during
acquisition, the focus after a filter change, the frame-count
refocus, a target-less wait and shutdown. A pass that keeps its target
sets the flag true again before its frame, and an acquisition as it
commits the target, so a target the planner recommends again after a
target-less wait, which parked the mount and which the document
therefore acquires again in full, has its flip and refocus rules back.
The two guide-run
rules (the last two below) are gated on `when params.guide == true`,
the run-stop rule
also on the event's reason, since their state read and their flag make
them safe at any point of the document but a target-less wait and
shutdown, where the mount leaves the target: `while
session.awaiting_target != true && session.shutting_down != true`
stands them down there (**The guide rules stand down for the wait**
and **And for shutdown**, above). The guide-watch rule is gated on
`when params.guide == true && event.train_id != null` and on `while
session.shutting_down != true` alone, and puts its
walk off during a target-less wait rather than drop it — rp emits its
event exclusively while guiding is active, the provider stops and
starts guiding only around a run it finds guiding, and an `imaging`
gate would race the acquisition's commit `set` (a firing evaluated in
that gap would be dropped for the rest of the watch episode, since the
degraded event fires once per episode). The `train_id` half keeps it
silent when the watch runs without a guiding train and legally emits
`train_id: null` — a null-addressed focus would only spam the
catch-log:

- `record-hfr-baseline` — on `frame_measured` of a light frame through
  the imaging train, when focus is on, `refocus_hfr_factor` (> 0) is
  set, the frame has a measured star (`hfr` not `null`) and a focuser
  position (`frame.focuser_position` not `null`), and no baseline holds
  for it: record its HFR as `session.baseline_hfr`, and what it was
  taken as, the event's `frame`, as `session.baseline_frame`. A
  baseline holds for a frame when it is set and `session.baseline_frame`
  equals the frame's `frame`: the same target, filter, binning,
  readout mode and exposure, with the imaging train's focuser in the
  same place
  (rp.md § Capture Tool Details, Measuring the frame). A frame with no
  measured star records nothing, and the next light frame is recorded
  instead; so does a frame whose focuser position `rp` did not record,
  which could be held against no other. The rule calls nothing and has
  no cooldown: the frame it must record is the first after the
  baseline cleared or stopped holding, whenever that falls. It comes
  first in the document, since queued actions run in document order
  (§ Triggers): a frame that also wakes a refocus rule is recorded
  before that focus clears the baseline again. A frame taken before a
  focus can still be recorded after it, when its measurement arrives
  once the focus has cleared the baseline, but no frame taken after a
  focus that moved the focuser holds against it, and the first of
  those is recorded in its place.
- `refocus-on-hfr-degradation` — on `frame_measured` of a light frame
  through the imaging train, when focus is on, `refocus_hfr_factor`
  (> 0) is set, a baseline holds for the frame and its HFR exceeds
  `baseline_hfr × refocus_hfr_factor`: re-run `focus_train` on the
  imaging train, unless a flip is near (**Close to a flip, the flip's
  own work stands in**, above). The two sides are compared in milli-pixels, both
  rounded (§ Expressions, *Semantics*), so a frame at exactly the
  factor does not refocus: 0.9 px against a 0.6 px baseline at a
  factor of 1.5, whose bare product computes as `0.8999999999999999`.
  The comparison is part of the `when` gate, so every light frame is
  compared, and `cooldown: "15m"` bounds how often the rule refocuses:
  after a focus that fails, which leaves the baseline, a frame still
  degraded refocuses again once the cooldown has passed, while a focus
  that succeeds clears the baseline, and the frames after it are held
  against one of their own. Its `while` gate asks again, at fire time,
  that a baseline holds for the frame: when a rule ahead of it in the
  same batch has refocused and cleared the baseline, the frame
  predates that focus and is not compared.

  The baseline is a light frame because the rule holds light frames
  against it: the same exposure, filter, binning and star-detection
  parameters, the same seeing and guiding blur. A focus run's own
  `hfr` is the best fitted point of a sweep of short frames, which a
  long light frame at the same focus exceeds by a ratio of about
  1.4–1.7 — rig2's 5-minute Hα frames measure 1.04–1.24 px with no
  trend, its focus runs 0.68–0.80 px — so held against it, a frame
  with focus unchanged would use up most of the factor. Every imaging
  focus that succeeds records `focus_train`'s `hfr` as
  `session.last_focus_hfr`, which no rule reads.

  Every focus of the imaging train that succeeds — the acquisition's,
  the one after a filter change, the frame-count refocus, the flip's
  and the two refocus rules' — clears `session.baseline_hfr`, so the next light frame
  measured is recorded as the new baseline, also when the focus left
  the focuser where it was. A frame of another kind gets a new
  baseline even with no focus that succeeds: another target, filter,
  binning, readout mode or exposure duration — an acquisition, or a
  filter change, whose focus failed, or a goal of another duration or
  readout mode through the same filter — or the focuser moved. Its `frame` differs from the baseline's, so the
  baseline no longer holds and the frame is recorded as the new one.
  A focus that fails leaves the baseline as it was: `focus-model` puts
  the focuser back where the call found it ([focus-model.md § Put-back
  and cancellation](focus-model.md#put-back-and-cancellation)), so the
  frames are what they were, and a degraded one tries again once the
  cooldown has passed. A guide walk moves no focuser of the imaging
  train and clears nothing. A focuser that moves on its own between
  frames, such as one compensating for temperature in its firmware,
  gives every frame a `frame` of its own, so the HFR rule never
  compares two of them, and the frame count and the temperature rule
  are the ones that refocus such a train.

  The two frame rules read the frame off the event: `rp`'s
  `frame_measured` names the train the camera ends and the capture's
  `frame_type` ([rp.md § Events](rp.md#events)),
  and the rules' `when` takes only `event.train_id == params.train_id`
  and `event.frame_type == 'Light'`. Every other frame rp captures is
  another train's, or untyped: a focus sweep's, a centring solve's,
  the guide camera's. A sweep run inside a trigger action — a refocus
  rule's, the flip's, a guide walk's — provokes events that reach the
  overlay at the next safe point on the tree, after the rule has
  ended, with `session.imaging` still true. Its captures name no
  `measure`, so no `frame_measured` comes of them.
- `refocus-on-temperature` — on `temperature_changed` (rp's
  [Focuser Temperature Watch](rp.md#focuser-temperature-watch)), when
  focus is on, `refocus_temperature_delta` (a parameter, default
  `1.0` °C; `0` disables) is set, the event's `sensor` is the imaging
  train's terminal focuser (`session.focuser_id`, learned from
  `get_train_info` at startup; a failed call leaves the rule off
  until a resume re-runs the step and learns it — a guiding train's
  own probe moving must not refocus the imaging train), and the reading
  differs from
  the temperature recorded at the last focus
  (`session.last_focus_temperature`) by at least the delta: re-run
  `focus_train` on the imaging train and record the new temperature,
  unless a flip is near (**Close to a flip, the flip's own work stands
  in**, above).
  The difference and the delta are compared in millidegrees, both
  rounded (§ Expressions, *Semantics*), so a drift of exactly the delta
  refocuses: 2.3 °C to 1.3 °C reaches a 1.0 °C delta although its bare
  difference computes as `0.9999999999999998`, as rp compares the
  drift that raises the event
  ([Focuser Temperature Watch](rp.md#focuser-temperature-watch)).
  **Every** focus of the imaging train — the acquisition sweep, the
  focus after a filter change, the frame-count refocus, the focus
  after a meridian flip and the two reactive refocus rules — records
  `session.last_focus_temperature`
  from its result's `temperature_c`, so the baseline is always the
  most recent focus; a result whose `temperature_c` is `null` (a
  focuser without a probe, or a failed read) keeps the previous value.
  Until the first focus has recorded a temperature the rule is
  silent, and a failed sweep leaves the baseline as it was, so the
  next event past the delta retries. rp's own delta (default 0.5 °C)
  bounds how often the event arrives; this parameter is how far the
  rig may drift before a sweep — the two are independent.
- `flip-when-due` — on `meridian_flip_due` (rp's
  [Meridian Flip Watch](rp.md#meridian-flip-watch), which decides when
  the mount's driver flips and makes the flip): call
  `acknowledge_meridian_flip`. The rule runs at a safe point, so the
  frame in flight has finished: the acknowledgement is the document's
  word that nothing of its own exposes or moves the mount. When `rp`
  answers `acknowledged: true` it stops guiding and flips the mount in
  the background, and the rule records the flip's `operation_id` and
  that guiding was on (`session.flip_restart_guiding`, `session.guiding`
  false), clears `session.recenter_due` and `session.drift_frame`:
  a frame from before the flip says nothing of the pointing after it,
  and the flip re-centres, or the run acquires the target again. It puts
  `session.frames_since_dither` and `session.exposure_since_dither` back
  to zero (**Dithering counts frames, exposure, or both**, above). It
  then reads `get_meridian_status` every 5 s until its
  `last_flip` names that `operation_id` with an outcome, `complete` or
  `failed`, or until `flip_state` is no longer `flipping` with no such
  outcome — an `rp` restart forgot the flip, so no outcome will come
  (at most 30 minutes). A read answers the outcome however the
  flip ended, where an `until_event` wait could match one event name
  and would have to sit out its timeout on the other. After a complete
  flip: re-center when `centering` is on, restore the rotator's angle
  when `rotate` is on, focus the imaging train when `focus` is on, and
  start guiding again when it was on, the guider selecting stars on
  the new side; after that restart, a guide refocus that
  `guide-af-on-degraded` put off for the flip, when
  `session.guide_refocus_due` is still set.
  The flip turns the optical train over, which can shift its focus: a
  mirror that flops, a focuser or camera that sags, tilt. Without the
  focus, every frame after a flip that moved it is taken out of focus
  until a refocus rule fires, and the HFR rule cannot fire before such
  a frame has been taken. The focus is the refocus rules' call:
  `focus_train` on the imaging train, `center` when centering is on,
  with the committed target; the focus recorded in
  `session.last_focus_hfr` and `session.last_focus_temperature` and
  `session.baseline_hfr` cleared;
  `session.frames_since_focus` back to zero; and a failure logged, the
  session going on at the current focus position. What the sweep
  provokes reaches the overlay once the rule has ended (§ Triggers),
  the focus recorded: its frames are untyped, which the frame rules
  pass over, and a probe reading taken during it is judged against the
  flip's focus. Otherwise — the flip failed
  and `rp` parks the mount for it, `rp` forgot it, or no outcome came —
  the rule logs
  it, clears the restart flag, sets `session.reacquire` and sets
  `session.parked` to `null`, and moves nothing: `rp` may have parked
  the mount, so the next pass acquires the target again from an unpark
  and the slew, onto the side the target now calls for (**A target-less
  wait parks; an acquisition unparks**, above). While `rp`'s unsafe
  spell lasts, the acquisition's gated `unpark` meets the safety gate
  and the run pauses until it ends (§ Safety Behavior). `rp` repeats
  `meridian_flip_due` while the flip waits, so a firing the
  `while` gate drops during an acquisition is answered at the next
  one, and a repeat drained after the flip is answered
  `acknowledged: false` and does nothing. Self-limiting: after the flip
  `rp` reports nothing due.
- `reacquire-past-the-meridian` — for a rig whose `rp` runs no
  [Meridian Flip Watch](rp.md#meridian-flip-watch)
  (`equipment.mount.meridian_flip.enabled: false`), where no
  `meridian_flip_due` comes: poll `get_meridian_status` every 30 s,
  and when it reports no `flip_state`, the mount on pier `west`,
  `time_to_flip_seconds` `0` — past the meridian on the side it
  started on — and `crossing` not true, set `session.reacquire`, so the
  next pass acquires the target again from the slew. While `crossing`
  is true, for the first 5 minutes past the meridian unless `rp`'s
  `planner.meridian_hold` says otherwise, the run images on: `rp` would
  not have the target acquired yet
  ([rp.md § Decision Logic](rp.md#decision-logic-inside-get_next_target)
  bullet 5), and the run would leave it for another one or wait. A slew
  made past the meridian flips a mount whose driver splits by hour
  angle; one that keeps its side on a slew stays where it is, and
  `cooldown: "15m"` bounds how often the rule tries. With the watch on
  the poll reports a `flip_state`, and the rule leaves the flip to `rp`.
- `recenter-on-drift` — on `frame_solved` of a light frame through the
  imaging train whose `offset_arcsec` is not `null`, when `centering`
  is on, `recenter_arcsec` is above zero and the frame is
  `session.drift_frame`: record the frame's offset from the target and
  its rotation (`session.frame_offset_arcsec`,
  `session.frame_rotation_deg`), and when the offset exceeds
  `recenter_arcsec`, log it and set `session.recenter_due`, which the
  next pass that keeps its target, or the one whose dither the solve
  ended during, answers with a re-centre (**Drift re-centres**, above).
  The two are compared in milli-arcseconds, both
  rounded (§ Expressions, *Semantics*), so a frame exactly at the
  threshold re-centres nothing. Its `while` gate asks again, at fire
  time, that the frame is still `session.drift_frame`: a flip
  acknowledged at the same safe point, ahead of it in the batch, has
  cleared the frame, which predates the flip. The rule is not gated on
  `session.imaging`: a solve that lands during a focus is still the
  newest frame's, and the re-centre waits for the next pass that keeps
  the target. One that lands during a target-less wait makes a re-centre
  due that the acquisition after the wait clears. A `frame_solved` with an `error`, of
  a frame that did not solve, records nothing and makes nothing due.
- `guide-af-on-degraded` — on `guide_focus_degraded` (rp's
  [Guide Focus Watch](rp.md#guide-focus-watch), emitted only while the watch is
  configured and guiding): `focus_train {train_id: event.train_id}` —
  the guiding train named by the event, so the document needs no
  guide-train parameter, and `center` when `params.centering` is true.
  The provider walks that train's refocus plan
  ([focus-model.md § Tools](focus-model.md#tools)), which is the
  guiding train's own focuser swept through the guide camera, with
  guiding stopped before the sweep and the target centred and guiding
  started again after it. A focuser the imaging train holds is left to
  the imaging train's own focus runs, and `rp` refuses the watch on a
  guiding train with no focuser of its own
  ([rp.md § Guide Focus Watch](rp.md#guide-focus-watch)). Re-fire
  pacing is the watch's own `cooldown`.
  The walk runs for minutes, and a flip waits for it, since a trigger
  lands between instructions. So the rule first reads
  `get_meridian_status`, inside the rule's `try`, and walks only when `time_to_flip_seconds` is
  `null` or above `focus_flip_clearance` (a parameter, default `1800`
  s, room for a sweep through the guide camera, the re-centre and the
  start of guiding). `rp` reads `0` for a flip that
  is due, the mount on pier West past the meridian, so a degraded focus
  then waits for the flip. A
  firing it skips sets `session.guide_refocus_due` to the event's
  `train_id`. The next start of guiding re-arms the watch on the
  degraded focus, so the watch alone would not fire again; whichever
  start comes first therefore runs the put-off refocus: `flip-when-due`
  after its restart of guiding, or the acquisition after its commit
  `set`, a target change and a resume included, since the defocus is
  in the guide focuser and neither moves it. It clears the flag and
  runs that `focus_train` exactly as this rule does — `center` and the
  `catch` included. During a target-less wait (`session.awaiting_target`
  set) the rule reads nothing and puts the walk off the same way: the
  mount is parked or parking, and the target the walk would re-centre on
  has set, so the acquisition after the wait walks the guide focus after
  its start of guiding, at the target it acquires. During shutdown
  (`while session.shutting_down != true`) the rule does nothing: no
  start of guiding follows that a walk could be put off to.
  The rule records nothing: the walk moves no focuser of the imaging
  train, so the imaging train's last focus, its HFR and temperature,
  the HFR baseline and the frames counted since it, stand.
  A failed call can leave guiding stopped: the re-centre or the start
  failed, or the call was cancelled after the stop. The watch is idle
  while the guider does not guide, so nothing would fire again and the
  night would image unguided. So the `catch` logs the error, reads
  `get_guiding_stats`, and when `session.guiding` is true and the
  guider reports `idle` or `paused`, sets `session.reacquire`, as
  `reacquire-on-guider-stop` does for a guider that stopped by itself:
  the next pass acquires the target again from the slew, and its
  `start_guiding` ends in a settled run or, after its three attempts,
  in a failed acquisition, which the pass after makes again. A lost star is left to `reselect-on-star-lost`.
  The read sits in a `try` of its own whose `catch` logs, so a guider
  that cannot answer costs the rule nothing more.

The other two rules answer `rp`'s
[Guide Run Watch](rp.md#guide-run-watch), which reports a run that has
lost its stars and a run that ended without `rp` asking:

- `reselect-on-star-lost` — on `guide_star_lost`: read
  `get_guiding_stats`, and when the state is `star_lost` call
  `start_guiding`, which there selects guide stars on a fresh frame
  and takes a new lock where they are
  ([guider.md § `guiding/start`](guider.md#post-apiv1guidingstart)).
  The mount is not slewed and the target is not centred again: under
  a cloud the plate solve fails as the star selection does, and an
  acquisition whose centring fails twice in a row ends the session,
  where this rule waits. A frame
  with no star fails the call, the `catch` logs it, and the event
  comes again after `rp`'s `star_lost_after` for as long as the loss
  lasts; the call carries no `retry`, since that event is the retry.
  The state read makes the rule safe at any point of the document but
  a target-less wait and shutdown: an event that is drained after the
  run has recovered or stopped starts nothing. During either the `while
  session.awaiting_target != true && session.shutting_down != true` gate
  drops the event, since a guider still running against a mount that
  parks has lost its stars for good, and a start there would guide a
  mount that does not track. The
  capture loop goes on between attempts, and a lost star never fails the
  session.
- `reacquire-on-guider-stop` — on `guide_stopped`, when
  `event.reason == 'guider'`: set `session.reacquire`. The dispatch
  loop's acquisition step runs on a target change or on that flag,
  which it clears as it begins, so the next pass, or the one whose dither
  the event came during, acquires the target again from the slew on:
  stop, slew, rotate, focus, centre, start guiding. Several of the
  reasons a guider stops for by itself mean
  that the mount has left the target: it slewed, parked, stopped
  tracking or changed its pier side
  ([guider.md § Stopping on its own](guider.md#stopping-on-its-own)).
  A start alone would then lock on whatever field the mount points
  at. The exposure in flight is not aborted. A `guide_stopped` of any
  other reason, a stop `rp` was asked for among them, sets nothing, and
  so does one during a target-less wait or shutdown (`while
  session.awaiting_target != true && session.shutting_down != true`):
  the acquisition after the wait acquires in full anyway, and counting it
  would bring the three-in-a-row stop below closer for a target the
  guider never lost; after shutdown nothing is acquired again, and the
  stop must not fail a session that has taken its frames.
  Each re-acquisition ends in a settled run or, after the three failed
  attempts of its `start_guiding`, in a failed acquisition, and the
  pass after it acquires again; a second failed acquisition in a row
  fails the session.
  Re-acquisitions that follow one another with no frame between them
  are counted: the acquisition step adds one to
  `session.reacquisitions` each time it begins on the flag, and a
  light frame recorded while the flag is unset, or a pass that waited
  for the cooler in its place, puts the count back to zero. A stop that finds the count at three fails the session with
  `fail`: the guider has by then stopped three re-acquired runs in a
  row before a frame was recorded under any of them, and a fault that
  comes back after every settle would otherwise slew, focus and
  centre until dawn. A run that stops now and then, with frames
  between, is acquired again each time, and nothing counts those.

In all four focus triggers the sweep call is wrapped in `try` with
a logging `catch`, and so are the focus after a flip and the deferred
guide refocus in `flip-when-due`: a failed focus sweep degrades the
night, but ending the session over it would be worse (tenet:
robustness). The document ships no `correction_requested` trigger:
nothing in the workspace emits a correction, so the trigger would be
untested. The engine's synthetic
`correction_requested` source is pinned by the engine's own tests.

**Re-entrancy.** The dispatch loop re-derives everything from the
blackboard + the planner: after a crash or safety interruption the same
loop continues from the persisted blackboard and the progress `rp`
derives from the frames on disk, with **zero** `once` markers.
Startup is idempotent (a cover that reads open is not opened again,
`start_cooldown` adopts a cooler already regulating at its rung), every
start sets `session.parked` to `null` and opens the cover whatever
`session.cover_closed` said, and a resume nulls
`session.target_name` and clears `session.guiding` (rp already stopped
guiding, or the crash did) so the first loop pass re-acquires —
unpark and tracking on (unpark on an unparked mount is a no-op),
re-slew, re-focus, re-center, re-start guiding — before capturing
again, regardless of what the interruption did to the mount. A stale
`session.guiding` flag costs at most one `stop_guiding` call, which is
idempotent by rp's contract.

**The cover opens at every start.** Startup reads `get_train_info` for
the imaging train and, when it names a cover calibrator, reads
`get_cover_state` on the train and calls `open_cover` on it, before any
acquisition unparks the mount,
retried three times 30 s apart, unless the cover reads `Open`,
or `NotPresent`: a panel with no cover, which `OpenCover` cannot move.
`rp`'s unsafe
transition closes every cover and opens none again
([rp.md § SafetyMonitor Polling](rp.md#safetymonitor-polling)), so a
resume after it finds the cover closed, whatever the resume's reason,
and this call is what opens it again, under a night as outside one: a
night opens its covers only at a session's start
([Sessions](#sessions)). A first start under a session whose start
opened the cover finds it open, and opens nothing. `open_cover` is gated, so a start
while conditions are unsafe pauses the run there. A train with no cover
calibrator skips the call. A read that fails, of the train or of its
cover, gets one `open_cover`, inside a `try` whose failure the document
logs at `info` and goes on: a calibrator unpowered, removed or with no
session in `rp` is one the unsafe transition skipped too, so it closed
nothing there, and the run images as it would without the step, while
one whose read alone fails may still have been closed, and the open
reopens it. A cover the call is made for that still does not open
after the retries fails the run before the mount is unparked: every
frame through it would be dark. The step and `start_cooldown`, like the
dispatch loop and its acquisitions' unpark,
sit inside the `try` whose `finally` warms the camera: a resume's
earlier start may have begun the cooldown, which a safety pause runs no
`finally` for, so a start that fails at either of them warms the camera
on its way out, and so does a failed unpark. The step records the cover's reading in
`session.cover_state` (`'none'` for a train with no cover calibrator,
`'unreadable'` for a failed read), which the next start, and the pass
that opens the cover again after a wait, overwrite, and sets
`session.cover_closed` `false`. A target-less wait closes the cover
and the next target opens it again with the same step, and the run's
end closes it (**A target-less wait closes the cover; the next target
opens it**, and **The run's end closes the cover**, above).

### `sky_flat.json` (the twilight-adaptation document)

Twilight sky flats: point the mount at the zenith, and per filter capture
flats while re-scaling the exposure after **every** frame against the
changing sky. This is the expression layer's stress test: unlike a
panel flat's find-then-capture
shape (`calibrator-flats`' `take_flats` — a panel that holds still, so
the search runs once and the converged duration is reused) the sky brightens or
dims continuously, so there is no separate search: every pass is
capture → measure → keep-if-in-band → rescale regardless. The full
document lives in `workflows/sky_flat.json`; the load-bearing decisions:

- **Flats are taken as the lights were.** A flat calibrates only a
  light taken at its binning, readout mode, gain and offset, so the
  document requires all four — `binning` (`"AxB"`), `readout_mode` (the
  name of one of the camera's readout modes), `gain` and `offset` — and
  every `capture` names them, so `rp` sets them on the camera before each
  frame ([calibrator-flats.md § Binning and camera
  settings](calibrator-flats.md#binning-and-camera-settings)). The three
  settings are required and `nullable`: `null` says the camera has no
  such property, and `rp` then leaves it alone. A run whose setting is
  `null` for a property `get_camera_info` reports the camera has, or
  named for one it reports the camera lacks, fails at its start, before
  anything moves, and so does a run on a camera that reports a readout
  mode whose list `rp` could not read when it connected; a readout mode
  the camera does not list is refused by `rp` at the first capture (the
  expression language has no list membership). A run names them rather
  than inheriting what the camera was left at, since after a night of
  goals in several modes the camera is in whichever the last goal named;
  a night whose lights used several settings runs the document once for
  each. A mode can change the camera's `max_adu`, so the target and the
  band are computed from the `max_adu` `get_camera_info` reports after
  the run's first frame has put the camera in the run's settings, and
  that first frame is judged against them; a resumed run keeps the
  target its first frame computed. A `target_adu_fraction` that is not
  positive fails the run at its start, before anything moves, and a
  `max_adu` that is not positive after the first frame fails it there.
- **The document is train-addressed.** It takes a required `train_id`,
  as `deep_sky.json` does, and passes it to `capture` and `set_filter`:
  `rp` resolves the train's camera and sole filter wheel
  (rp.md § Optical Trains). The camera's limits come from
  `get_camera_info` on the camera `get_train_info` names for the train.
  The train it names is the train a run's own lease names
  ([The run's lease](#the-runs-lease)), and the document names no lease.
- **Pointing is computed, not configured.** Zenith right ascension is
  the local sidereal time (`get_local_sidereal_time`, plus an optional
  `ra_offset_hours`, normalized with the
  `((x % 24) + 24) % 24` idiom because `%` follows the dividend's
  sign); zenith declination is the site latitude, which the document
  takes as a required parameter (`site_latitude_degrees`). The offset
  moves the pointing east of the zenith along the site's parallel, by
  about `15° × ra_offset_hours × cos(latitude)`, because the twilight
  sky is not flat: at the zenith it is brighter toward the sunset, and
  further east brighter toward the eastern horizon, so the flattest
  part of it lies a few degrees east of the zenith at dusk and west of
  it at dawn. Where, how far that is off flat and how it moves with the
  season is in [docs/skills/sky-flats.md](../skills/sky-flats.md).
  `slew` requires tracking, so the order is unpark → tracking on →
  `start_cooldown` → slew → tracking **off** (stars trail through
  untracked flats and median-combine away in the stack). The start
  (the cover, unpark, tracking on, `start_cooldown`), the flats and the
  park sit in a `try` whose `finally` calls `start_warmup` outside a
  night, so a start that fails warms the camera too; a run the night
  starts, given the night's date in its `night` parameter, leaves the
  camera cooling for the night's next run and its end, as
  `deep_sky.json` does.
- **The cover opens at every start and closes at the run's end.**
  Before the pointing steps, the train's cover is opened by the same
  step `deep_sky.json` runs, for the reason it gives: `rp`'s unsafe
  transition closed it and opens nothing again. A sky flat through a
  closed cover never reaches the band; the rescale would climb to the
  ceiling and close the window for nothing. The `finally` closes the
  cover after its `start_warmup`, as `deep_sky.json`'s does (**The
  run's end closes the cover**, above): inside a night as outside one,
  however the run ends, for a train with a cover calibrator whose panel
  has a cover (`session.cover_state` not `'none'` or `'NotPresent'`),
  with a failure logged at `info` that fails nothing. A run the night
  starts at dusk leaves the cover closed for the run after it, which
  opens it at its own start, and one at dawn leaves it closed for the
  session's end.
- **The exposure window belongs to the operator.** `min_exposure_duration` /
  `max_exposure_duration` parameters are intersected with the camera's own
  limits from `get_camera_info` (`max(...)` / `min(...)`, with a
  fail-fast guard when the intersection is empty) — real flats have
  tighter floors (shutter and banding artifacts) and ceilings (star
  trails, window length) than the sensor does.
- **Every frame rescales; in-band frames count.** A frame whose median
  lands within `tolerance` of `target_adu` increments the filter's
  count (`session.flat_count`) and the report total; an out-of-band
  frame is logged and discarded (the file stays on disk — the stacking
  software selects by the report, not the engine). The band's edges,
  `target_adu × (1 ± tolerance)`, are computed once per run in
  milli-ADU and rounded (`session.band_low_milli_adu`,
  `session.band_high_milli_adu`), and each frame's median is rounded
  the same way (`session.median_milli_adu`). The band check and the two
  window checks below compare against the same edges, so a median
  exactly on an edge is in the band and never also too bright or too
  dark: with `max_adu` 50000, `target_adu_fraction` 0.1 and `tolerance`
  0.13, a median of 5650 is kept, where the bare product
  `5000 × 1.13` computes as `5649.999999999999`. Either way the next
  duration is `clamp(duration × target/median, exp_min, exp_max)` —
  with a `median == 0 ? duration × 2` guard, since a zero median
  cannot be scaled from.
- **Every frame names the sky.** Each `capture` sends
  `light_source: "sky"`, which `rp` records on the frame's exposure
  document (`rp.md` § Capture Tool Details, *Light source*). It sends
  no `frame_type`, so the frame keeps the flat `<uuid8>.fits` name and
  gets no `IMAGETYP`. Named or not, a sky flat is refused while unsafe
  and cancelled in flight.
- **The twilight window closes; the document notices when a frame
  captured *at* a rail is still out of band.** The window checks run
  **before** the rescale, so `session.duration` still holds the
  duration the measured frame was actually captured at — a rail must
  be tested by a real frame before it can close the window (checking
  after the rescale would end the run a frame early: a mid-range frame
  whose rescale merely *clamps* to the ceiling says nothing about what
  a ceiling-length frame would read). At dusk (`dawn: false`, the
  default) a frame at the floor that is still too bright means the
  window hasn't opened yet — `wait` 30 s and re-test; a frame at the
  ceiling that is still too dark means the window is over — set
  `session.window_over`, which ends the frame loop *and* gates the
  filter loop (later filters would only be darker). That holds for
  filters that pass about as much light as each other. The document
  takes the filters in the order the run lists them, and at dusk the
  order that makes the most of the window lists the filter that needs
  the most light first, so the one that meets the ceiling passes the
  least light, and the filters after it pass more
  and would still be in band: a narrowband filter ends a run's broadband
  filters, and S or H ends O, which passes about two and a half times
  their light on rig2. So narrowband and broadband flats are separate
  runs, and a run starts early enough that each of its filters finishes
  before the ceiling ([docs/skills/sky-flats.md](../skills/sky-flats.md)). At dawn
  (`dawn: true`) the two reactions swap. Exhausting the frame loop's
  budget (`count + max_extra_attempts` passes, a `$expr` bound) without
  reaching the count is treated the same as a closed window — logged at
  `info!` and ended with a partial report rather than failed: partial
  flats are usable, and the session-level report
  (`session.report.total_frames`, `session.report.window_over`) says
  what happened.
- **Re-entrancy without a recovery branch.** The cover's open and the
  pointing steps are idempotent and simply re-run on resume (the cover
  the unsafe transition closed opened again, a fresh LST, a fresh slew —
  wherever the safety park left the mount); `session.filter_index` is
  the totals-traversal cursor; the per-filter frame counter resets via
  an **index marker** (`session.counting_index`) instead of
  unconditionally, so a resumed run continues the current filter's
  count rather than recapturing it; and `session.duration` carries
  across filters and across resume (the previous filter's converged
  duration is a better starting point than `initial_duration`). The
  frame loop is a `while` (checked before each pass), so a resume that
  lands after a filter's count is already met captures nothing extra.

The adaptation math cannot be pinned against OmniSim — the simulator's
image content does not track exposure duration — so the engine's exec
tests run the shipped document against scripted
medians (convergence, discard-and-rescale, both window closures, the
budget fallback), and the BDD scenarios pin the plumbing end-to-end
(zenith slew from live LST, per-filter captures, park, and the cover
opened before the unpark and closed after the park).

### `night_flats.json` (the night's panel flats)

Panel flats for the lights the night took, and for no others. The
document asks `rp`'s `get_flats_needed` which flats tonight's light
frames still need, the binnings and camera settings they were taken at
and the filters they were taken through, less the lights `count` flats
of tonight already cover ([rp.md § Tonight's Flats](rp.md#tonights-flats)), and
takes `count` flats through each of those filters with one
`take_flats` call per group ([calibrator-flats.md](calibrator-flats.md)).
A night runs it as an end run, so every session's end takes the flats
of the lights that session took, at dawn or after the roof closed,
before the end warms the cameras ([A night](#a-night), step 7):

```jsonc
"night": {
  "runs": [ { "workflow": "deep_sky", "params": { "train_id": "main" } } ],
  "end_runs": [ { "workflow": "night_flats", "params": { "train_id": "main", "count": 25 } } ]
}
```

The flats are taken at the exposure and panel brightness
`calibrator-flats` learned per train, filter, binning and settings, so
each group's filters must be trained at its settings (`train_flats`);
the document reads nothing of that store itself. They are taken with the
camera at its cooling setpoint, as the lights were: the night's runs
leave the camera cooling, and the end warms it only after its end runs
([A night](#a-night), step 7). The document lives in
`workflows/night_flats.json`; the load-bearing decisions:

- **Parameters.** `train_id` (required) names the imaging train whose
  lights get their flats. `count` (default 25) is the flats per filter
  in each group, and the count `get_flats_needed` judges tonight's flats
  by, so that a group a crash cut short is taken again at the next end.
  `night` (default `""`) is the night whose lights get their flats,
  which the night schedule fills for an end run with the night the
  session belongs to; left `""`, as on a `POST /runs`, `rp` reads the
  night the call falls in.
- **Panel flats need no sky.** `on_unsafe` is `continue`
  ([Safety Behavior](#safety-behavior)), as an end run's must be: every
  call the document makes is ungated, and the roof may be shut.
- **The groups are read once.** The run's first start calls
  `get_flats_needed` and keeps its `settings` on the blackboard
  (`session.settings`), with the index of the group it is taking
  (`session.settings_index`). A run resumed after a crash of
  `session-runner` reads nothing again: it takes up the group it was
  taking, from that group's first flat, and leaves the groups before it
  alone.
- **Each skipped light is logged.** Every `skipped` entry is logged at
  `warn!` once, at the read, with its settings, filter, light count and
  reason: those lights have no flats tonight.
- **One set per rotator angle.** A group whose `rotator_angle_degrees`
  is not `null` turns the train's rotator to that angle first
  (`move_rotator`), so the flats are taken at the angle its lights
  were: lights taken at two angles in a night get two sets of flats.
- **One `take_flats` per group.** Each call names the group's
  `binning`, `readout_mode`, `gain`, `offset` and `filters` as they are
  (`filters` is `null` on a train without a sole filter wheel), `count`
  and the train. A call that fails — a filter untrained at the group's
  settings or with a stale record, both refused before anything moves,
  or a cover that does not close — is logged at `warn!` with the group
  and the error, and so is a rotator move that fails, and the next
  group goes on: one untrained filter costs
  that group's flats, not the night's. The run completes either way.
- **No group, no flats.** A session that took no light, or whose lights
  tonight's flats already cover, answers no group, and the run logs at
  `info!` that the night needs no flats and completes.
- **A bounded loop.** The group loop is a `while` over the groups,
  bounded at 64 passes. A night of more groups than that logs at
  `warn!` that the groups from the 65th on have no flats, naming the
  first of them, and completes.

The document's calls are pinned by the engine's exec tests against
scripted results (one `take_flats` per group with the group's settings,
the rotator turned to a group's angle first,
a failed group logged and the next taken, no group, the skipped lights
logged, a resume that takes up the group it was taking), and its
validation by the golden-document suite. Which lights the groups hold
is `rp`'s, pinned by its own BDD.

### `exposure_model.json` (the night's model upkeep)

Keeps the `exposure-model` provider's figures current
([exposure-model.md](exposure-model.md)). The provider does nothing by
itself, so a night asks it, as an end run after the flats:

```jsonc
"night": {
  "runs": [ { "workflow": "deep_sky", "params": { "train_id": "main" } } ],
  "end_runs": [
    { "workflow": "night_flats", "params": { "train_id": "main", "count": 25 } },
    { "workflow": "exposure_model", "params": { "train_id": "main" } }
  ]
}
```

It makes four calls, in this order:

1. `grade_frames` with `only_new`: each night that is due, as one with a
   frame without a grade is, measured and recorded in the frames'
   documents and FITS headers, where `rp` judges it
   ([The grade](exposure-model.md#the-grade)).
2. `fit_sky_model`: the sky, over every frame there is, the night's among
   them, published to `rp`.
3. `collect_highlights`: how bright each target is, by the same frames,
   published to `rp`, so that the next night's planner has the targets
   imaged for the first time.
4. `score_frames` with `only_new`: the frames the provider's record does
   not have yet, against what was predicted of them
   ([The scored record](exposure-model.md#the-scored-record)).

The document lives in `workflows/exposure_model.json`; the load-bearing
decisions:

- **`rp` must not gate the four tools.** The provider's entry in `rp`'s
  `plugins[]` names each of them in its `gate` map:

  ```json
  "gate": {
    "grade_frames": "none", "fit_sky_model": "none",
    "collect_highlights": "none", "score_frames": "none"
  }
  ```

  beside the provider's other tools
  ([exposure-model.md § Registration in `rp`](exposure-model.md#registration-in-rp)).
  `rp` gates a provider's tool that the map leaves out. At a session that
  the roof ended, the call of a gated tool is refused with the safety
  error, which is a safety pause and no error a `try` catches
  ([Safety Behavior](#safety-behavior)): the run waits for the roof, the
  calls after it are not made, and the cameras' warm-up waits with it, up
  to `end_runs_timeout`. `get_safety_status` lists the tools `rp` gates.
- **Parameters.** `train_id` (required) names the imaging train.
  `first_night` (default `""`, every frame) is the first night that the
  last three calls read, for a train that has changed in a way the fit cannot
  see
  ([exposure-model.md § `fit_sky_model`](exposure-model.md#fit_sky_model-train_id-first_night-last_night)):
  a fit made by hand with a `first_night` is replaced at the next end by
  one over what this parameter says. `grade_frames` is not given it: `rp`
  counts the frames of every night toward their goals, so every night is
  graded. The provider's `grading.reference_first_night` is what keeps the
  star counts of a changed train apart.
- **The grades come first,** because the fit and the scores leave out a
  frame whose grade reads cloud, and no frame is scored before it has a
  grade. Where the grading fails, the fit screens the new frames by the
  sky temperature and the background alone, and their scores wait for the
  next run. A grade `rp` refuses does not fail the step while it stores
  others: the step's log line carries `failed`, the refused ones by their
  reason, and `headers_behind`, how many frames' FITS headers could not
  take their grade. The next run grades their night again
  ([exposure-model.md § `grade_frames`](exposure-model.md#grade_frames-train_id-first_night-last_night-only_new)).
  The first run on a rig with months of frames records a grade
  for each, one call of `rp`'s after the other.
- **The scores come last,** so that the first run on a rig with months of
  frames ends with all of them scored, in sample, against the fit it has
  just made. The night's own frames lose nothing by it: the provider holds
  a frame against the fit that stood when it was taken, and not against one
  that has seen it. A night whose run failed is scored by the next one.
- **What a repeat changes.** It fits and collects again, over the same
  frames, and leaves the frames whose sky has been scored as they are, save
  those that frames taken since, or a new grade, show under cloud
  ([exposure-model.md § Thin cloud](exposure-model.md#thin-cloud)). It
  grades a night whole again once it has a frame without a grade, or one
  whose FITS header was left behind its grade. It
  scores the others: those taken since, and those without a sky score,
  which come out the same unless the camera has got its first fit that holds
  their filter, or a new measurement of the mode, or the target's row has
  changed, in between. So a resumed run makes the calls again, and a
  night's second session scores its own frames and what they show of the
  first's.
- **It moves nothing.** All four are arithmetic on `rp`'s records: no
  device is touched and no frame is taken, so `on_unsafe` is `continue`
  ([Safety Behavior](#safety-behavior)), as an end run's must be, and the
  roof may be shut. The cameras warm after it, as after every end run.
- **It fails no night.** Each call stands in a `try` of its own. One that
  fails, because the provider is down or has too few clear frames to fit,
  is logged at `warn!` with the error, the figures published before it
  stand, and the next call goes on. The run completes either way.
- **A rig without the provider** has none of the four tools in `rp`'s
  catalog, so the catalog layer refuses the run before it starts. The
  schedule logs that at `warn!` and starts the next end run
  ([A night](#a-night), step 7).

The document's calls are pinned by the engine's exec tests against
scripted results (the order and the nights of the four calls, a step that
fails and leaves the others), and its validation, with the provider's
tools and without them, by the golden-document suite. `exposure-model`'s
BDD suite runs it against a real `rp` and provider, conditions safe and
unsafe.

## Error Handling Summary

| Failure | Behavior |
|---------|----------|
| Document fails schema/catalog/parameter validation | `POST /runs` returns the error; nothing executes. |
| `POST /runs` while a run is running or paused | `409 Conflict`; the active run is unaffected. |
| `POST /runs` while the night schedule holds the run slot | `409 Conflict`, with `active_run_id` `null` and an error naming the night schedule. |
| `POST /runs` whose lease `rp` refuses (another workflow, or the night, holds one of its trains or the mount) | `409 Conflict` carrying `rp`'s refusal, which names that lease's handle and holder; nothing runs (§ The run's lease). |
| Tool call errors, the JSON-RPC internal error included (after `retry`) | Workflow error → nearest `catch`, `finally` blocks run; uncaught → the run ends `failed`, `GET /runs/{id}` carrying `outcome: "failed"` and the error. |
| Tool result carries a correction | Synthetic `correction_requested` trigger; not an error. |
| Expression error (null arithmetic, division by zero) | Workflow error at that instruction, same propagation as tool errors. |
| `wait` timeout | Workflow error. |
| Trigger `when`/`while` gate errors or yields a non-boolean | Fails the session past any `catch` around the safe point, message prefixed with the trigger id — a gate that cannot be evaluated is an authoring bug; silently never-firing would hide it. |
| Uncaught error in a trigger `do` block | Fails the session past any `catch` around the safe point, `finally` blocks run, message prefixed with the trigger id; wrap the body in `try` for a resilient trigger. |
| Loop `max_iterations` exhausted (`until`/`while`) | Loop completes with `result.converged = false`; not an error. |
| SSE stream drops | Reconnect with `Last-Event-ID`; exact replay within `rp`'s 512-event retention; on `stream_gap`, log and continue (§ Event Subscription). |
| Poll-trigger tool call fails | `debug!` log, skip cycle. |
| `rp` cancelled or refused the run's call for safety | Safety pause: no `finally`, blackboard kept, wait for safe conditions in-process, then re-execute from the root with `_recovery.reason = "safety_interruption"` (§ Safety Behavior). |
| `rp`'s unsafe transition, notified by `safety_changed` or by the lease's refusal | `on_unsafe: "pause"`, the default: a safety pause at the next safe point, a `wait` cut short; `"continue"`: the run carries on (§ Safety Behavior). |
| `rp` unreachable (request-level failure) | Outage pause: reconnect with backoff up to `rp_outage_grace`, confirm safe conditions, re-execute from the root with `_recovery.reason = "rp_outage"`; grace spent → the run fails. |
| `rp` refused the run's call because its lease is not held | After the unsafe transition, an `rp` restart or an idle end, the lease is taken again with a fresh id. A call `rp` refused itself is sent again under it: an ungated call goes on, and a gated one meets the safety gate, a safety pause while conditions stay unsafe. A call whose refusal came from inside it, a provider tool's, is a workflow error, retryable and catchable. A release, or a re-acquire `rp` refuses, ends the run `failed`, and a run of the night's ends the night (§ The run's lease). |
| `POST /runs/{id}/stop` | Next safe point (in-flight call completes), `finally` best-effort, run ends `stopped`; a paused run ends at once. |
| Engine crash / power failure | Blackboard reflects every completed `set`; on restart the run manifest is resumed by itself (`_recovery.reason = "engine_restart"`) per the re-entrancy contract. |
| Blackboard write fails | Workflow error (fail loud — continuing with unpersistable state would silently break resume). |
| Night schedule: `rp` unreachable at a step | Retried with backoff (1 s → 30 s) until the phase's deadline: a start's steps until dawn, an end's until the next dusk (§ Night Schedule → Errors). |
| Night schedule: a tool error at a step | Logged at `warn!`; the night goes on with its next step, and the end runs whatever happened at the start. |
| Night schedule: `session-runner` restarts | `night.json` carries the night on from its phase, at any time of day (§ Night Schedule → Restarts), under the lease whose id it keeps while that lease is live. |
| Night schedule: another workflow holds a train or the mount at a session's start | The acquire is tried again every minute until dawn; a night that never gets its lease powers nothing and starts no run (§ Night Schedule → The night's lease). |
| Night schedule: the night's run paused for safety | Resumed within `secure_after`, nothing ends: the run re-executes from the root, opening its own cover again; paused past it, the session ends as at dawn, and a night with runs left starts another once the roof reads safe, the stopped run starting again (§ Night Schedule → Sessions). |
| Night schedule: another workflow holds a train or the mount at an end without a lease | The end's acquire is tried again every minute until the next dusk, and the end secures the rig once it holds the lease (§ Night Schedule → A night, step 7). |

## Limits of format version 1

Format version 1 has no `script` node (the key is reserved), no
container-scoped triggers (a `while` gate scopes a trigger), no parallel
container, no sub-workflow imports or templates, and no typed
array-element declarations: an `array` parameter is an opaque JSON
array — the sky-flat document's filter plan needs no more, and an
element-shape mistake fails loudly, as a run-time expression error
instead of a load-time finding. `ui-htmx` has no document editor.

## Module Structure

```
services/session-runner/
  schema/workflow-v1.schema.json   The published document schema
  workflows/                       First-party documents (installed with the service)
  src/
    main.rs            CLI entry point (rusty-photon-service-lifecycle)
    lib.rs             ServerBuilder (two-phase: build → start)
    config.rs          Service configuration and the checks a start
                       applies to it
    doctor.rs          `doctor` subcommand
    error.rs           SessionRunnerError (thiserror)
    document/          Document model, schema-layer and catalog
                       validation, parameter binding, workflow-name
                       resolution
    expr/              Expression parsing + evaluation
    blackboard.rs      session.* state + atomic persistence
    engine/            Tree execution, safe points, trigger queue, resume
    events.rs          SSE client (Last-Event-ID replay)
    mcp_client.rs      rp-mcp-client wrapper to rp's /mcp; the
                       three-way error mapping
    runs.rs            Run registry + supervisor: the POST /runs lifecycle
                       (the start the night schedule's runs share),
                       pause/resume waits, run manifests, self-resume on startup
    night/             The night schedule (§ Night Schedule): the `night`
                       block and its load checks, night.json, the night's
                       clock over rp's civil twilight, the cut rules, a
                       session's start from its safety wait to the
                       cooldown, its runs, its end and the checks after
                       it, and the loop that runs the
                       sessions and keeps night.json on the night ahead
    routes.rs          Axum router: POST /runs, GET /runs[/{id}], POST /runs/{id}/stop,
                       GET /night, POST /validate, GET /health
```

The engine walks the tree by recursion, one boxed future per
instruction, so a run's stack grows with its document's nesting, and a
trigger action that runs at a safe point adds its own nesting on top.
A run is a task on one of the service's tokio worker threads, whose
stack is tokio's default 2 MiB. The engine keeps each level of it small:
an instruction's own work, the tool client's call and the safe point
after each instruction are each built in a frame of their own and boxed
(`exec_kind_boxed`, `call_boxed`, `safe_point_boxed` in
`src/engine/exec.rs`), so no frame on the path holds an MCP request, the
trigger actions a safe point runs, or the locals of an instruction kind
it is not running. A debug build gives every future an `async fn`
awaits and every local it has a stack slot of its own, and so does an
AddressSanitizer build: built inline, those futures and locals would
make every level cost tens of kilobytes, and a trigger action at a safe
point a dozen levels deep would overflow the stack. An optimized build
inlines, and an inlined helper would build its future in the caller's
frame before moving it to the heap, so the three helpers are never
inlined. The deepest document validation admits — its JSON nested 128
levels, the most `serde_json` parses — runs on 2 MiB with a tool client
whose call future is over 16 KiB, a trigger action nested as deep as it
can be running at a safe point nested as deep. A unit test pins it, in
a debug build with the rest of the tests and at opt-level 1 under both
of `safety.yml`'s sanitizers ([pre-push.md](../skills/pre-push.md#safetyyml)).

## Testing Strategy

Testing follows [`docs/skills/testing.md`](../skills/testing.md).

### Unit tests

- Document parsing and validation: every instruction type, every schema
  error (unknown key, missing loop bound, duplicate trigger id, reserved
  names, `script` reservation message).
- Parameter binding: defaults, unknown and missing names, each type's
  check, and `nullable` — `null` bound for a nullable parameter and
  refused for one that is not, a required nullable parameter left out
  refused, a `null` default bound.
- Expression evaluation: every operator/function, every namespace, null
  handling, division by zero — table-driven, exhaustive.
- Engine semantics against a mock MCP-client trait: sequencing, `result`
  scoping, `set` persistence ordering, `try`/`catch`/`finally` paths
  (including finally-does-not-mask), `retry`, loop bounds and
  `result.converged`, a `wait`'s duration, literal or computed (a
  computed one that is no duration string failing at the wait), trigger
  safe-point interleaving, `once`/`cooldown`
  bookkeeping, and the unsafe transition by `on_unsafe`: a `pause` run
  paused at its next safe point, a `wait` cut short, whether the
  transition came by `safety_changed` or by the lease's refusal after
  the spell, and a `continue` run carrying on until a gated call.
- Blackboard: atomic write, reload, reserved-key protection.
- The night schedule against a mock MCP-client trait and an injected
  clock: dusk and dawn from the twilight window and the offsets, the
  safety wait bounded by dawn, the camera check's one retry, its
  give-ups and the cameras it passes over, the runs in turn and the
  wait for an operator's run, an end stopping a paused run, every cut rule and the re-checks after an end,
  a session ending at dawn, once its runs are done and once its run has
  been paused for safety for `secure_after`, the next session after an
  early end starting the stopped run again, a run resumed sooner ending
  nothing, a `continue` run keeping the session through a spell, and a
  restart from each phase of `night.json`.

### BDD tests (Cucumber, rp-harness)

Full process topology (OmniSim + `rp` + `session-runner`, plus
`focus-model` for the deep-sky document, which names `focus_train`) via
`bdd_infra::rp_harness`, the harness `calibrator-flats`' suite shares.
Under Cargo the suite finds `focus-model`'s binary like `rp`'s, in the
workspace `target/`, so build both first.

| Design section | Feature file | Representative scenarios |
|----------------|--------------|--------------------------|
| Runs + validation | (unit tests, `routes.rs` / `runs.rs`) | invalid document rejected at `POST /runs`; unknown tool named in error; parameter type mismatch; a second run refused with `409`; `GET /runs/{id}` states; stop lands at a safe point; the manifest round-trips; the pause/resume waits against a scripted client |
| Event subscription | `events.feature` | an `until_event` wait satisfied by an event emitted during an earlier instruction (pins subscription-from-run-start); a wait whose event never arrives fails the session at its timeout rather than hanging |
| Triggers | `triggers.feature` | a trigger action lands between exposures, never during one (proved by SSE seq order); `once` fires exactly once across three captures; cooldown suppresses firings inside its window; a poll trigger fires through its `when` gate; a trigger that fails inside a `try` fails the run, and the `catch` does not run |
| Resume | `recovery.feature` | SIGKILL the engine mid-capture-loop → restart → the run resumes **by itself** (self-resume on startup) → progress continues without repeated frames (exposure totals prove it); `once` marker not re-run (`filter_switch` count proves it); an rp outage pauses the run (`paused` / `rp_outage`, service healthy, blackboard kept) and the run completes against the restarted rp — on the same port, as a real restart would — with only the remaining frames; a call answered with the JSON-RPC internal error is retried per its instruction and then fails the run, with no outage pause |
| Safety | `recovery.feature` | a SafetyMonitor unsafe reading pauses the run end-to-end through rp's own machinery (rp cancels the in-flight call with `cancelled: safety` and refuses the run's further gated calls with `SafetyUnsafe`; the run reports `paused` / `safety` and keeps its blackboard) and the safe transition resumes it in-process — the resumed run captures exactly the remaining frames, the once marker is not re-run, and the completion deletes the blackboard; a run waiting with no call in flight, whose document leaves `on_unsafe` at `pause`, is paused by rp's `safety_changed` and re-runs its start once safe; one whose document says `continue` completes while conditions still read unsafe; and a `pause` run started while rp reads unsafe pauses before its first instruction, then runs once safe. The notice the run's lease carries when the event stream missed one (a refusal as ended at the unsafe transition, met by the run or by the night that shares its lease) is pinned by the lease and engine unit tests; a transition after the pass's read of safe conditions reaching the pass, by the runs unit tests (what the wait for safe conditions leaves on the pass's events) and an engine unit test (an unsafe event before the first instruction). rp-side specifics (the per-tool `SafetyUnsafe` gate, `safety_changed` events) are pinned in rp's own `safety.feature` |
| Deep-sky document | `deep_sky.feature` | the shipped `deep_sky.json` against a computed night sky (site + planner targets placed so a candidate is viable at test time): the full cycle completes (start_cooldown → unpark → slew → center → capture ×N → park → start_warmup); a run on a warm camera takes its light frames after `cooler_stabilized`, and after `cooler_unreachable` when no rung is reachable; a closed cover first in the imaging train's devices is opened before the mount unparks and closed when the run ends (one `open_cover_complete`, an `unpark_complete` after it, one `close_cover_complete`, after the shutdown's `park_complete`, the simulator's cover reading closed); the planner's exposure plan drives the capture duration (a 2 s plan finishes a session the 300 s parameter default could not); a target whose integration goal is met ends the session through rp's derived progress (the frames `capture` wrote) → exhaustion → `end_of_session`, with exactly the goal's frame count and no `max_frames` budget; a goal binned 2x2 is met the same way, by frames captured at 2x2, which `rp` counts by the binning their file names carry; a session started after dawn (a computed morning site — Sun risen and climbing) ends on the planner's `end_of_session` with zero slews and zero frames; a target sinking below its per-target altitude floor switches the dispatch loop to the second target (a second slew, frames on both sides of it); a guided run whose only target sinks below its floor (both with `rp`'s `planner.acquisition_margin` at `0s`, since their floors are timed in seconds), with `no_target_wait` at seconds, stops guiding and parks the mount once for the wait (one `park_complete`, after the first `guide_stopped`), and unparks and acquires the target that rises above its floor (a second `unpark_complete` after the park, a second slew, frames on both sides of it); a run whose first target sinks while the only other one, just past its transit, is still crossing the meridian acquires that one once it is clear, with no `park_complete` and a single `unpark_complete`; with the simulator's cover first in the imaging train, a run whose only target sinks below its floor closes the cover for the wait (one `close_cover_complete`, after the wait's `park_complete`) and opens it again before it unparks for the target that rises (one `open_cover_complete`, after the close, an `unpark_complete` after it, the simulator's cover reading open); `refocus_every` refocuses the imaging train before the frame after the count (rp's focus bracket around the provider call: exactly two `focus_started` for three frames at a `refocus_every` of 2, the acquisition's and the one between the second frame and the third); each light frame's capture answers at download and has `rp` measure the frame end-to-end (a `frame_measured` for each of the three light frames but those `rp` skipped, each written while it was still measuring an earlier one — its `exposure_complete` before that frame's `frame_measured` ([rp.md § Capture Tool Details](rp.md#capture-tool-details), Measuring the frame) — and none for the sweep's), and frames of the simulator's one star field refocus nothing (exactly one `focus_started`, the acquisition's) — whether `rp`'s measurement finds a star in a simulator frame is the detector's coin flip ([testing.md §5.13](../skills/testing.md#513-a-sweep-against-omnisim-pins-its-star-threshold--the-simulators-frames-are-not-starless)), so the captures' `answer_at` and `measure`, the baseline itself, a steady HFR held against it (rig2's 1.04–1.24 px frames against a 0.76 px focus run), a degraded frame, a frame at exactly the factor, a refocus at most once per cooldown however many degraded frames come, a new baseline after a refocus or a change of filter, duration, binning or readout mode, a frame with no focuser position, a failed refocus, a measurement that comes a frame late — its refocus after the next frame, and one of a frame taken before a focus that moved the focuser held against no frame taken after it — and the order of the HFR rules among the refocus rules are pinned by the engine exec tests against scripted `frame_measured` events; a target whose plan turns from Red to Green, on an imaging train with the simulator's filter wheel, is focused once at its acquisition and once after the change that keeps it — two `filter_switch`, exactly two `focus_started`, one of them after the second `filter_switch` — so the acquisition's own filter change costs no second sweep; a meridian flip `rp` reports due — the mount synced onto a target just east of the meridian, so the acquisition lands on pier West and the target crosses during the run — is acknowledged between exposures, and `rp` flips the mount to pier East (`meridian_flip_complete`, and no `meridian_flip_started` while a frame exposes: the flip may start while the last frame is still being written) while the run goes on capturing; with `focus` on and a focuser in the imaging train, a completed flip is followed by a focus of the imaging train (exactly two `focus_started`, the acquisition's and the flip's, one of them after `meridian_flip_complete`); a safety interruption resumes with re-acquisition (two `centering_complete`); a guided session (`guide: true` against the harness guider stub) starts guiding after acquisition, dithers on the `dither_every` count, or on the `dither_interval` of exposure, and stops guiding before the park (`guide_settled` / `dither_settled` / `guide_stopped` counts prove it); a guided session of two targets whose goals are each as many frames as `dither_every` dithers neither before the second target's slew nor after the last frame (no `/dither` request at the guider stub); rp's Guide Focus Watch over a degrading stub HFD script fires the document's `guide-af-on-degraded` trigger end-to-end: the `focus_started` of rp's bracket around the `focus_train` on the event's guiding train proves the wiring (sweep success is not asserted, per the OmniSim flat-HFR rule), with a guiding train that shares no focuser, whose plan sweeps its own focuser through the guide camera; with a plate-solver stub that answers a light frame's solve apart from a centring frame's solve (by the frame's path: rp files light frames under the target's directory and centring frames flat), a light frame that solves past `recenter_arcsec` re-centres the target once, at the next pass (two `centering_complete`, the second after the first `frame_solved`), frames that solve under it re-centre nothing (one `centering_complete`, a `frame_solved` with no error for every light frame), and frames that do not solve re-centre nothing (one `centering_complete`, a `frame_solved` with an error for every light frame). Every deep-sky scenario runs the real `focus-model` beside `rp`, registered with the `focus_tools` bracket and a starless `trains.main` block (`bdd-infra`), because a run's catalog check needs `focus_train`. The guider stub's device report names the simulator's mount and, on a rig with a guiding train, that train's camera, which an in-process Alpaca camera serves (the simulator has one camera, and the imaging train holds it), so `rp`'s check of the guider's devices passes before the document's `start_guiding`. The full guided call cadence, the `guide-af-on-degraded` wiring (`center` passed when `params.centering` is true, nothing recorded of the walk, `session.reacquire` set by the `catch` when a failed call left the guider idle or paused, the walk skipped inside `focus_flip_clearance` of the flip and `session.guide_refocus_due` set, the put-off `focus_train` run by whichever start of guiding comes first — `flip-when-due`'s restart or the acquisition's, after a target change or a resume too — with the rule's `catch`, and the flag cleared by it), the failed acquisition (an unpark, slew, centring or start of guiding that fails costing the pass its frame, `abort_slew` after a failed slew or centring and after nothing else, an `abort_slew` that fails passed over, the next pass naming no current target and acquiring again — a failed re-acquisition of the target being imaged included — a second failed acquisition in a row, on the same target or another, failing the run with its error and warming the camera, an acquisition that succeeds, a target-less pass or a resume between two failed ones keeping the run, the start of guiding retried three times in each acquisition, a slew `rp` stops for safety pausing the run with nothing counted, and the re-acquisition count's failure, raised by its trigger at a safe point inside the acquisition, failing the session as it would anywhere else), the `flip-when-due` rule (the acknowledgement, the reads of `get_meridian_status` until `last_flip` names the flip's outcome, then the re-centre, the focus of the imaging train when `focus` is on and the restart of guiding after a complete flip, in that order — the focus with `center` when `params.centering` is true, recorded, a failed call logged and guiding started again, the sweep's untyped frame waking no frame rule and a probe reading taken during it judged against the flip's focus while the next frame is recorded as the flip's HFR baseline, and no focus with `focus` off or after a flip that did not complete; an `acknowledged: false` answer doing nothing more; a failed flip, one an `rp` restart forgot (`flip_state` no longer `flipping`, no outcome: one read), and one that reports no outcome in 30 minutes, the rule moving nothing and the next pass acquiring the target from `unpark` and `set_tracking`, with `session.reacquire` set, `session.parked` null and the restart flag cleared), the `reacquire-past-the-meridian` rule (with no `flip_state` and the mount on pier West past the meridian the next pass acquires again; with a `flip_state`, on pier East, or while rp reports the target `crossing`, nothing), the focus after a filter change that keeps the target (`focus_train` between `set_filter` and the capture, one focus for a filter change on a target change, `center` passed when `params.centering` is true, the focus recorded, a failed call logged and the frame taken, the sweep's probe readings waking no imaging-loop rule while the next frame wakes them), the frame rules' gate (the HFR rules recording only a light frame through the imaging train among untyped, Dark and other trains' frames, and a refocus rule's sweep frame, drained after the rule, recorded as no baseline), the frame-count refocus (before the frame after the count, and none after the run's last frame; one sweep on a pass whose filter change, change of target or acquisition again focuses; a failed sweep logged, the frame taken and the count started again; a frame taken before a rule's refocus left out of the count, so the frame-count refocus follows `refocus_every` frames taken at the rule's focus and, at a `refocus_every` of 1, never comes before a frame has been taken at it; a probe reading taken during the sweep waking no imaging-loop rule; the frame after it recorded as the new HFR baseline), the target-less wait (a park once however many passes the wait spans, `stop_guiding` before the park only while guiding, a failed `stop_guiding` logged and the park made, the guide rules standing down for the wait (a `guide_star_lost` and a `guide_stopped` of reason `guider` during it, the park's own safe point included, calling and setting nothing; a `guide_focus_degraded` during it reading nothing and walked after the next acquisition's start of guiding; the rules answering again from the pass that names a target), the guide rules standing down for shutdown (a failed `stop_guiding` at shutdown, then `guide_star_lost`, `guide_focus_degraded` and a `guide_stopped` of reason `guider` at the shutdown park's safe point calling and setting nothing, the run completing; `session.shutting_down` cleared at a start, so a run resumed after its shutdown began has the rules back), a failed park logged and made again at the next target-less pass, the wait of `no_target_wait`, a run that starts target-less parking without unparking, a `no_target_wait` under 10 s failing the start before anything moves and one of 10 s accepted, a target the planner recommends again after the wait acquired in full — unpark, `set_tracking`, slew — with its imaging-loop rules back, shutdown's park skipped after the wait's), the wait out of a `meridian_crossing` (no park, no close of the cover and no stop of guiding, a minute a pass or `no_target_wait` when that is less, the target before it acquired again after it and named to the planner no more, unless the run was about to acquire it again: then named on, with `reacquire` true at each pass until it is acquired), the acquisition's unpark (made unless `session.parked` is `false`, so at a run's first acquisition, a resume's included, and not at a later target change), the light frame's `capture` at its goal's binning, readout mode, gain and offset (a setting the goal leaves unset, and all four on a pass with no plan, sent as `null`), the filter set again after a failed centring (a re-centre's before its frame, an acquisition's after `abort_slew`, a guide refocus's before the guider's state is read, and, when that set fails, at the next pass as a filter change), the drift rule (`solve` on the light frame's capture only with centering on and `recenter_arcsec` above zero; an offset past the threshold re-centring at the next pass that keeps the target — `stop_guiding`, `center_on_target` on the committed target, `start_guiding`, no slew and no dither, the dither's count and its interval both starting again from the re-centre — or, when the solve ends during a pass's dither, after that dither and before its frame, and one exactly at it or under it re-centring nothing; a frame that does not solve re-centring nothing; the solve of a frame taken before a centring, a re-centre's, an acquisition's or an acknowledged flip's, passed over; a failed re-centre logged and guiding started again; a threshold at or under `centering_tolerance_arcsec` failing the start), the planner call naming the run's current target (`current_target` null before the first acquisition, after a target-less wait and at a resume's first pass, then the target the run acquired), the dither interval (a dither after the frame that brings the exposure to `dither_interval`, whatever mix of sub lengths adds up to it, after every frame when a sub is as long as the interval, and none with `guide` off or the interval `0s`; whichever of `dither_every` and `dither_interval` comes due first, both starting again from the dither; a failed dither starting both again, and so do an acquisition of another target, one of the same target after the guider stopped, an acknowledged meridian flip, whose newest frame is left out of both, and a resume), the dither's place in the pass (ahead of the frame, after a filter change's focus and a frame-count refocus; none before another target's acquisition, a target-less wait or the session's end, nor after the run's last frame; a guider stop that comes during it answered by an acquisition before the frame, and a flip that falls due during it, on a pass that has just focused too, by the flip before the frame, or, when the flip's centring fails, by the session's failure with no frame after it), the `rotate` cadence (train-addressed `get_next_target`, `move_rotator` at the recommendation's angle between slew and capture, off by default, failure non-fatal), the cover step (a cover reading `Open` or `NotPresent` left alone, a failed read of the train or the cover answered by one `open_cover` whose failure the run goes on past, a cover that does not open after three attempts 30 s apart failing the run before the unpark), the wait's close (after the park, once however many passes the wait spans, none for a train with no cover calibrator or a panel with no cover, a failed close logged and made again at the next target-less pass, the close made whether the park succeeds or not and not made again by the park the next pass retries), the cover opened again at the first pass that names a target after the close (the start's read and open, before the filter change and the unpark, a cover that does not open after three attempts failing the run before the unpark, a failed read answered by one `open_cover` whose failure the run goes on past, nothing read or opened at a pass after a wait that closed nothing, a resume's start opening it whatever the flag said), the run's end closing the cover (after shutdown's park, on a failed run and in a night's run too, nothing after a wait that closed it or for a train with no cover, a failed close logged and the run completed), a start that fails at `start_cooldown`, and a second acquisition in a row that fails at its unpark, warming the camera through the `try`'s `finally`, and the `refocus-on-temperature` rule (fires only for the imaging train's terminal focuser, only past the delta, only once a focus has recorded a temperature, `0` disables, a null `temperature_c` keeps the baseline, a failed `get_train_info` leaves the rule off) are pinned by the engine exec tests against scripted tool results — a sweep never succeeds against OmniSim's starless frames, so the temperature baseline the rule needs cannot be seeded end to end. The planner's rotation of a plan is pinned by `rp`'s own planner BDD; the deep-sky harness has no simulated rotator |
| Guide-run rules | `guide_run_rules.feature` | the shipped `deep_sky.json`'s two guide-run rules against `bdd-infra`'s guider stub, with `rp`'s `star_lost_after` shortened to 2 s: a lost star gets one more `start_guiding`, with no slew and no centring, and the session runs to its last frame; a star the guider cannot find again is asked for at each `guide_star_lost` while the frames go on, and the run completes; a run the guider stopped by itself is acquired again from the slew on; a stop `rp` was asked for starts no re-acquisition. The count of re-acquisitions that fails the session, a re-acquisition whose three starts fail, and then the acquisition after it, and an event drained after the run has recovered or stopped are pinned by the engine exec tests against scripted tool results: a trigger lands between exposures, so whether a frame resets the count before the next stop depends on engine ordering that a process-level scenario cannot hold still |
| Sky-flat document | `sky_flat.feature` | the shipped `sky_flat.json` end-to-end against OmniSim: a computed night site with the mount taught the site and synced near the zenith → the session slews to the zenith from live LST, captures exactly the plan's flats through both filters at `1x1` in the simulator camera's one readout mode, `Default`, with `null` for the gain and the offset it does not have, and parks (a 0.5 target fraction with 1.0 tolerance makes every OmniSim frame in-band, so the counts are deterministic — the simulator's image content does not track exposure); with the simulator's cover first in the imaging train and closed, the run opens it before the mount unparks and closes it when the run ends (one `open_cover_complete`, an `unpark_complete` after it, one `close_cover_complete`, after the `park_complete`, the simulator's cover reading closed). The adaptation math (rescale-always, discard-and-recapture, both window closures, the budget fallback), every capture's binning, readout mode, gain and offset (a `null` sent as `null`), a setting `null` for a property the camera reports or named for one it lacks failing the run before anything moves (and `null` settings passing on a camera without the properties), the target and band computed from the `max_adu` read after the run's first frame and kept by a resumed run, the run's parameters (a run without `gain` refused, one with a `null` gain bound), and the end's close of the cover (after the park, in a night's run and on a failed run too, nothing for a train with no cover calibrator or a panel with no cover, a failed close logged and the run completed) are pinned by engine exec tests running the shipped document against scripted results |
| Run lease | `run_lease.feature` | a run started by `POST /runs` holds a lease on the imaging train its `train_id` names and the mount, under `session-runner run <session_id>`, and gives it back when it completes; a start while another workflow's lease holds the train answers `409` naming that lease's handle and holder; an operator's release of the run's lease by its handle ends the run `failed`, naming the release; after the unsafe transition ends the lease, the resumed run takes it again and completes; a document that names `lease_id` fails the start with `400`. Which refusals send a call again and which raise a workflow error, the renewals, and a re-acquire `rp` refuses are pinned by the unit tests against a scripted `rp` |
| Night schedule | `night.feature` | without a `night` block `GET /night` reports phase `off` and nothing else; with one, at a computed site whose dawn has passed, the schedule reports the night ahead in phase `day`, its dusk and dawn the night's civil twilight ends moved by the offsets, and writes the same to `night.json`; a run that names no document fails the start; at such a site with a daily output mapped to the simulator's camera, a start in the day parks the simulator's mount, cuts the stub power box's daily output and moves `night.json` to the night ahead, and dawn stops a run the previous process left; at a computed site whose dusk has passed, with that output off and no safety monitor, the schedule takes the night's lease on the imaging train and the mount, switches the output on, checks the camera and runs the two configured runs to their ends under `night-<date>-0` and `night-<date>-1`, both under the night's lease, and once both have ended ends the session, in phase `after_end`, the daily output cut and the lease released; with a safety monitor and a two-second `secure_after`, a run waiting with no call in flight is paused by the unsafe transition, the session ends, its daily output cut, and once the roof reads safe the next session powers the rig up again and starts that run again under the same index; a night with no configured run leaves the daily output on at dawn and takes no lease. A roof that reads unsafe until dawn, the night's lease refused and tried again, taken again after a restart, ended for good and released after an end's cut, the camera check's retry and give-ups and the cameras it passes over, the covers' retries, the runs in turn, the end runs (each started in turn under the night's lease after the end's park and before its warm-up and given the session's night, as each of the night's runs is, none in an end that owes none, while the stopped run still holds the slot or after an operator released the night's lease, the owed flag set at the power-up and cleared by the end that ran them, so an end a restart takes up again starts them only while still owed, a refused one passed over, one still going at `end_runs_timeout` stopped, the window counted from the first start and not cut at the end's deadline) and every cut rule are pinned by the unit tests, the service restarts inside `power_up` are `rp`'s, pinned in `rp`'s own power BDD against restart stubs, and a restart of `session-runner` from each phase of `night.json` by the unit tests too |

Every scenario starts its run with `POST /runs` on session-runner and
observes it through `GET /runs/{id}`; nothing registers with rp. The
resume scenarios pin the engine's own supervision — the safety wait, the
outage reconnect, and the startup self-resume — because nothing outside
`session-runner` supervises a run.

Scenarios that need a document the shipped set doesn't provide (a
targeted `until_event` wait, resume fixtures) execute purpose-built
documents from `tests/fixtures/workflows/`; the spawned service's
`workflows_dir` is a per-scenario merge of `workflows/` and that fixtures
directory.

A separate TLS + auth smoke scenario (`auth.feature`) spawns only
session-runner itself with `server.tls` and `server.auth` configured and
proves `/health` requires HTTP Basic Auth over HTTPS. `doctor.feature`
runs only the binary's `doctor` subcommand: the shared doctor smoke,
and a `night` block whose run names no document, which fails
`config.full-shape` naming `night.runs[0].workflow`.

### Golden documents

The shipped `workflows/*.json` are validated in CI against both the
validation walk and the published schema (a unit test walks the
directory), so a format change that breaks a first-party document fails
the build. The validation corpus additionally embeds `deep_sky.json` and
`sky_flat.json` verbatim, and the engine's exec tests execute them
against `rp`-faithful mock results — the shipped artifacts, not copies,
are what the unit suites pin.

## Future Considerations

- **Luau script handlers** (`script` nodes): stateless per-event handlers
  with blackboard-only state, preserving the re-derive resume model; the
  coroutine-yield boundary is where deterministic replay would attach if
  ever needed.
- **Document editor in `ui-htmx`** driven by the JSON Schema, including an
  expression condition-builder.
- **Sub-workflow composition** (`{"call": "…"}`) once shipped documents
  show real duplication.
