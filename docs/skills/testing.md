# Skill: Writing and Organizing Tests

## When to Read This

- Before writing any new tests (unit, BDD, or property-based)
- Before adding a new feature to a service (see the checklist in Section 9)
- Before migrating existing integration tests to BDD
- Before writing tests for `ui-htmx` or any other browser-facing service (see Section 10)

Tests of the CI's JavaScript actions under `.github/actions` are not Rust:
[ci-logic.md](ci-logic.md#tests) covers them.

## Prerequisites

- Read the service's design document (`docs/services/<service>.md`) per AGENTS.md Rule 1a
- Familiarity with the Rust test ecosystem (`cargo test`, `#[test]`, `#[tokio::test]`)
- For BDD tests: the `cucumber` crate (cucumber-rs)

---

## Procedure

### 1. Test Pyramid: Which Test Type to Use

The project uses four testing layers. Each serves a distinct purpose.

#### 1.1 BDD Tests (Feature Files + Cucumber)

**Purpose:** Living specifications. These are the primary test type for service behavior.

**Why this matters:** Feature files are the canonical contract for
everyone outside the service team -- plugin authors, frontend developers,
reviewers, integrators. When someone asks "what does this endpoint
return?" or "what is the wire format for X?", the answer should be a
feature file, not the Rust source. This is what makes BDD primary, not
optional: the test suite **is** the spec, and a reader should be able
to learn the system's behavior from `tests/features/` alone. Every
assertion in a scenario is also documentation -- write the scenarios
with that in mind (see §2.5 on keeping contract constants visible in
the feature file rather than buried in step code).

**Use BDD tests for:**
- All observable device behavior (connect, disconnect, read values, evaluate state)
- Configuration loading and validation
- Error conditions that a user or integrator would encounter
- Cross-cutting concerns (concurrency, polling, state transitions)
- Any scenario where the Gherkin description itself has documentation value

**Do NOT use BDD tests for:**
- Wire protocol serialization/deserialization (use unit tests)
- Internal data structure invariants (use unit tests or property tests)
- ASCOM compliance (use ConformU)
- Fuzz-like edge case exploration (use property-based tests)

#### 1.2 Unit Tests (Rust `#[test]` / `#[tokio::test]`)

**Purpose:** Fast, focused verification of internal components.

**Use unit tests for:**
- Protocol parsing and serialization (in `src/protocol.rs` `#[cfg(test)]` module)
- Error type conversions and Display implementations (in `src/error.rs` `#[cfg(test)]` module)
- Configuration defaults and deserialization (in `src/config.rs` `#[cfg(test)]` module)
- Pure functions and data transformations
- In-source `#[cfg(test)]` modules for module-private logic

#### 1.3 Property-Based Tests (proptest)

**Purpose:** Discover edge cases through randomized input.

**Use property tests for:**
- Determinism invariants (same input always produces same output)
- Robustness (no panics on arbitrary input)
- Round-trip properties (serialize then deserialize returns original)
- Domain invariants that should hold for all inputs

#### 1.4 ConformU Integration Tests

**Purpose:** ASCOM Alpaca protocol compliance.

**Use ConformU tests for:**
- Verifying a service conforms to the ASCOM Alpaca standard
- They self-skip unless `CONFORMU_PATH` names a ConformU binary, so they
  are inert in the ordinary `cargo` / `bazel` suites and run in the nightly
  `conformu.yml` rotation (locally: `bazel test --config=conformu`)
- Each ConformU mode runs under a 30-minute deadline — the limit of
  `conformu.yml`'s per-service Windows step, the shortest step a suite runs
  in — so a wedged ConformU fails the test naming the mode
  instead of hanging a local `cargo test`
- Each ConformU mode writes its log into the run's own scratch directory,
  never ConformU's per-user log folder, whose file names (the time to the
  millisecond) collide between runs in parallel. The log goes with the
  directory; everything in it is also in the test output

**Two runners, one rule.** `bdd_infra::run_conformu` drives ConformU's
URL-argument verbs, which call `SetFullTest()` after reading any settings
file: the run is always ConformU's full test set. The runner therefore
takes a typed `bdd_infra::FullRunSettings` of timeouts and delays — no
selection flag, no tolerance — so nothing a test writes can be silently
overridden, and no test can quietly soften a verdict (tolerances *are*
honoured by those verbs and raise no alert). Use it unless the device has a
documented capability gap the full set cannot accommodate; then, and only
then, use `run_conformu_from_settings`, which honours the selection in a
hand-written file and logs a configuration alert per omitted test. The
caller passes the alerts it expects, word for word: the runner reads the
verdict from ConformU's results file and fails on an error, an issue, or any
other alert set, so the file cannot make an alert-raising deselection the
test does not document. Settings that narrow or soften a run without any
alert (camera caps, `SwitchExtendedNumberTestRange`, tolerances) escape that
check, so a settings file leaves them at ConformU's defaults. The runner also
refuses, before ConformU starts, a `TelescopeTests` dictionary missing any
key. Such a run can never produce a `docs/validation/` record
(planetarium-bridge is the worked example). Adding a field to `FullRunSettings` means checking, in the
ConformU source, that the setting is read on the URL-verb path, carries no
`[MandatoryInFullTest]` attribute, cannot loosen a verdict, and does not
change which tests run (so no `DomeTests`, `TestPerformance`,
`ProtocolTestPrimaryUrlStructure`, `SwitchExtendedNumberTestRange` or
camera caps).

---

### 2. BDD Feature File Rules

These are the most important rules. Feature files are both tests and documentation.

#### 2.1 One Feature File Per Concern

Organize feature files by functional area, not by implementation module. Each feature file should answer the question: *"What does the system do regarding [concern]?"*

**Good file names (concern-oriented):**
- `safety_evaluation.feature` -- How safety rules are evaluated
- `connection_lifecycle.feature` -- How the device connects and disconnects
- `file_polling.feature` -- How file changes are detected
- `configuration.feature` -- How configuration is loaded and validated

**Bad file names (implementation-oriented):**
- `device_tests.feature` -- Too vague
- `serial_manager.feature` -- Names an internal component, not a behavior
- `misc.feature` -- No organizing principle

#### 2.2 Feature Descriptions State the Contract

The `Feature:` line plus its description should read as a specification, not a test plan. State the behavioral contract: what the system does, what rules apply, what the defaults are.

**Good:**
```gherkin
Feature: Safety evaluation rules
  The safety monitor evaluates file content against configured parsing rules.
  Parsing rules are evaluated in order; the first match determines safety.
  No match defaults to unsafe.
```

**Bad:**
```gherkin
Feature: Safety evaluation tests
  Tests for the safety evaluation logic.
```

#### 2.3 Scenarios Describe Outcomes, Not Procedures

A scenario title should state **what happens** (the outcome), not **what you do** (the procedure). A reader should understand the expected behavior from the title alone.

**Good:**
```gherkin
Scenario: Device starts disconnected
Scenario: First matching rule wins
Scenario: Disconnected device reports unsafe via is_safe
Scenario: Fail to connect when monitored file does not exist
```

**Bad:**
```gherkin
Scenario: Test device connection
Scenario: Check rule priority
Scenario: Call is_safe when disconnected
```

#### 2.4 Use Scenario Outlines for Parameterized Behavior

When the same behavioral pattern applies to multiple inputs, use `Scenario Outline` with `Examples`. This makes the pattern explicit and the variations easy to scan.

```gherkin
Scenario Outline: Contains rule evaluation
  Given case-insensitive matching
  And a contains rule with pattern "OPEN" that evaluates to safe
  And a contains rule with pattern "CLOSED" that evaluates to unsafe
  And a device configured with these rules
  When I evaluate the safety of "<content>"
  Then the result should be <expected>

  Examples:
    | content              | expected |
    | Roof Status: OPEN    | safe     |
    | Roof Status: CLOSED  | unsafe   |
    | roof status: open    | safe     |
    | Unknown status       | unsafe   |
```

Use individual scenarios (not outlines) when different inputs need different setup or tell different stories.

#### 2.5 Make Contract Constants Explicit in Steps

Step expressions should expose the values being checked, not hide them
behind opaque adjectives. A reader of the feature file should learn the
contract -- specific numbers, field names, status codes, wire-format
positions -- without opening any Rust code. This is what makes feature
files documentation; an opaque `should be valid` step is a hole in the
spec.

**Bad -- the contract lives in the step implementation, invisible to a reader:**
```gherkin
Then the response should have a valid ImageBytes header
```

**Good -- the constants live in the feature file, where plugin authors and reviewers can see them:**
```gherkin
Then the image pixels header should match these constants (i32 little-endian):
  | field                     | offset | value |
  | metadata_version          | 0      | 1     |
  | data_start                | 16     | 44    |
  | image_element_type        | 20     | 2     |
  | transmission_element_type | 24     | 8     |
  | rank                      | 28     | 2     |
```

A single step definition iterates the table, parses each value at the
declared offset, and asserts equality. The spec is now legible to a
plugin or frontend author without `cargo doc` or grepping the source.

**When to use a Gherkin data table:**
- Validating a wire-format header, status-code matrix, or any structured
  output where the relationship between fields is the contract.
- Parameterizing the same assertion shape across many fields.

**When literal step text is enough:** for one or two values, a plain
step is more readable than a one-row table -- `Then the response status
should be 200` is already explicit. The same principle applies:
`Then bitpix should be 16` beats `Then bitpix should be valid for U16`,
because "valid" forces the reader into the step source to recover the
meaning.

#### 2.6 Use `@serial` Tag for Tests With Side Effects

Tag features or scenarios with `@serial` when they depend on timing, shared resources, or file I/O that cannot safely run in parallel.

```gherkin
@serial
Feature: File content polling
```

#### 2.7 Use `@wip` Tag for Scenarios Without Implementation Yet

This project's design-first / test-first workflow (see
[development-workflow.md](development-workflow.md)) sometimes requires
landing BDD scenarios on a feature branch *before* the production code
that makes them pass exists. The `@wip` tag lets such scenarios live in
the repo as durable design artifacts without breaking the green-suite
invariant.

```gherkin
@wip
Feature: Basic image measurement tool
  ...
```

The runner in `bdd.rs` filters scenarios tagged `@wip` (at feature or
scenario level) out of the default suite. Once the corresponding
implementation lands, **remove the tag** in the same commit that turns
the scenarios on for real.

To enable this in a service's `bdd.rs`, swap `.run_and_exit("tests/features")`
for `.filter_run_and_exit("tests/features", filter_fn)`:

```rust
.filter_run_and_exit("tests/features", |feat, _rule, sc| {
    let is_wip = feat.tags.iter().any(|t| t == "wip" || t == "@wip")
        || sc.tags.iter().any(|t| t == "wip" || t == "@wip");
    !is_wip
})
```

**Use `_and_exit` — never plain `filter_run` / `run`.** The bare variants
return the cucumber summary and let the test binary exit 0 even when
scenarios fail. Because BDD tests use `harness = false`, `cargo test --test
bdd` only fails when the binary exits non-zero, so plain `filter_run` makes
scenario failures silently green in CI, for as long as nobody reads the
log. The `_and_exit` variants have identical signatures plus the side
effect of panicking with the failure summary when the run fails, which
`bdd_main!` turns into a non-zero exit — there is no reason to prefer the
bare form.

Use `@wip` only for not-yet-implemented behavior. A scenario that fails
intermittently belongs in an issue, not behind `@wip`. A scenario that
documents a deferred feature you are not actively working on belongs in
a follow-up ticket, not in the repo with `@wip`.

#### 2.8 Avoid Gherkin Parser Pitfalls

These are known issues with the Gherkin parser used by cucumber-rs:

- **Do NOT start description lines with `Rule`** -- it is a Gherkin 6+ keyword and will be parsed as structure, not text.
- **Do NOT use `|` in step text** -- it is the table delimiter. Use symbolic names mapped in step definitions instead.
- **Regex patterns go in step definitions, not feature files.** Use human-readable names in features (e.g., `"safe_or_ok"`) mapped to actual patterns in code via a resolver function.
- **A `{string}` parameter cannot carry inner quotes.** `{string}` matches
  a quoted run with no `"` inside it, so a row whose value is a JSON object
  (`{"url": "..."}`) or a JSON string (`"main-cam"`, which doubles up into
  `""main-cam""`) matches nothing. Give the step a regex sibling that takes
  the rest of the line and parses it as JSON:

  ```rust
  #[when(
      regex = r#"^I save rp's setup page after setting the file's "([^"]+)" to the JSON (.+)$"#
  )]
  ```

  and spell the row `... to the JSON <value>` with the bare literal in the
  `Examples` cell. §2.9 explains why such a mismatch is not self-announcing.

#### 2.9 Every Runner Calls `.fail_on_skipped()`

A step that matches no step definition is reported `Skipped` by cucumber
and **passes**: the scenario ends there, the remaining steps never run,
and the suite exits 0. A scenario can therefore lose its `When`/`Then`
-- to a renamed step, a `{string}` row that cannot match (§2.8), a
deleted step definition -- and stay green forever while reporting itself
as a scenario. Through a `{string}` step, three of the four rows of rp's
outline `Retired pre-train config keys are rejected as unknown fields`
would pass that way: its JSON object and its two `"main-cam"` values cannot
match (§2.8).

Every `bdd.rs` therefore calls `.fail_on_skipped()` on the `Cucumber`
builder, which turns a skipped step into a failed one:

```rust
MyWorld::cucumber()
    .fail_on_skipped()
    .run_and_exit("tests/features")
    .await;
```

This is not the same guarantee as `_and_exit` (§2.7): `_and_exit` makes a
*failing* scenario fail the binary, `.fail_on_skipped()` makes a
*non-executing* one fail at all. A new suite needs both.

`tools/ci/check_bdd_runners.py` asserts both calls over every
`tests/bdd.rs` in the repo, on the `stable / clippy` gate, so a new suite
cannot be born without them.

Cucumber's escape hatch is the `@allow.skipped` tag on a feature,
rule, or scenario. Do not reach for it. A step with no definition is a
missing step or a dead scenario; write the step, or delete the scenario.
Behavior that is not implemented yet belongs behind `@wip` (§2.7), which
filters the scenario out of the run rather than running it hollow.

---

### 3. Step Definition Rules

#### 3.1 Organize Steps by Concern, Matching Feature Files

Each feature file should have a corresponding step definition module. Steps that are shared across features (like connection steps used in both `connection_lifecycle.feature` and `file_polling.feature`) go in the module matching their primary concern.

```
features/                        steps/
  configuration.feature    ->      config_steps.rs
  connection_lifecycle.feature ->  connection_steps.rs
  safety_evaluation.feature  ->   safety_steps.rs
  file_polling.feature       ->   polling_steps.rs
  concurrency.feature        ->   concurrency_steps.rs
```

#### 3.2 Steps Must Be Reusable Across Scenarios

Write step definitions that are generic enough to be composed across scenarios. The same `Given a monitoring file containing {string}` step is used in connection, polling, and concurrency scenarios.

**Good (reusable, parameterized):**
```rust
#[given(expr = "a monitoring file containing {string}")]
fn monitoring_file_containing(world: &mut MyWorld, content: String) {
    world.create_temp_file(&content);
}
```

**Bad (scenario-specific):**
```rust
#[given("a file with OPEN content for safety test")]
fn setup_safety_file(world: &mut MyWorld) {
    world.create_temp_file("OPEN");
}
```

#### 3.3 Use `expect()` in Given/When Steps, `assert!` in Then Steps

- **Given** steps set up preconditions. If setup fails, the test infrastructure is broken -- use `expect()` or `unwrap()` to fail fast with a clear message.
- **When** steps execute the action under test. Use `unwrap()` for actions that should succeed, or capture errors into `world.last_error` when testing failure paths.
- **Then** steps verify outcomes. Use `assert!`, `assert_eq!`, or `assert_ne!` with descriptive messages.

```rust
// Given: fail fast on setup problems
#[given(expr = "a monitoring file containing {string}")]
fn monitoring_file(world: &mut MyWorld, content: String) {
    world.create_temp_file(&content);  // uses expect() internally
}

// When: capture errors for failure scenarios
#[when("I try to connect the device")]
async fn try_connect(world: &mut MyWorld) {
    match device.set_connected(true).await {
        Ok(()) => world.last_error = None,
        Err(e) => world.last_error = Some(e.to_string()),
    }
}

// Then: assert with context
#[then("the result should be safe")]
fn result_safe(world: &mut MyWorld) {
    let result = world.safety_result.expect("no safety result");
    assert!(result, "expected safe but got unsafe");
}
```

#### 3.4 Use a Pattern Resolver for Complex Values

When feature files need to reference technical values (regex patterns, JSON, binary data), use human-readable symbolic names in Gherkin and resolve them in step definitions.

```rust
fn resolve_regex_pattern(name: &str) -> String {
    match name {
        "safe_or_ok" => r"Status:\s*(SAFE|OK)".to_string(),
        "danger_or_error" => r"Status:\s*(DANGER|ERROR)".to_string(),
        "invalid_bracket" => "[invalid(".to_string(),
        other => other.to_string(),
    }
}
```

This keeps feature files readable while allowing precise technical control.

#### 3.5 Distinguish "I do X" from "I try to do X"

Use separate step definitions for actions expected to succeed vs. actions expected to fail:

- `When I connect the device` -- calls `unwrap()`, fails the test if the action fails
- `When I try to connect the device` -- captures the error into `world.last_error`

This makes the intent clear in both the feature file and the step definition.

---

### 4. World Struct Rules

#### 4.1 Use `Option<T>` for State That Builds Incrementally

The World struct accumulates state across Given/When steps. Use `Option<T>` for values that are set during the scenario and `Vec<T>` for collections that grow.

```rust
#[derive(Debug, Default, World)]
pub struct MyWorld {
    pub config: Option<Config>,           // Set once during setup
    pub device: Option<Arc<MyDevice>>,    // Built from accumulated state
    pub rules: Vec<ParsingRule>,          // Grows with each Given step
    pub last_error: Option<String>,       // Captured in When steps
    pub temp_dir: Option<TempDir>,        // Manages temp file lifetime
}
```

#### 4.2 Put Setup Helpers on the World Struct

Common setup logic (creating temp files, building configs, constructing devices) should be methods on the World struct, not free functions in step files. This keeps step definitions thin.

```rust
impl MyWorld {
    pub fn create_temp_file(&mut self, content: &str) -> PathBuf { ... }
    pub fn build_config(&self, file_path: PathBuf) -> Config { ... }
    pub fn build_device(&mut self) { ... }
}
```

#### 4.3 Use `TempDir` for File Lifecycle

The `tempfile::TempDir` stored in the World struct ensures automatic cleanup when each scenario ends. Never use hardcoded paths for test files.

#### 4.4 Wrap Devices in `Arc` for Concurrency Scenarios

Concurrency scenarios spawn multiple async tasks that all need access to the device. Store devices as `Arc<Device>` in the World struct from the start. This avoids needing different World types for concurrent vs. sequential scenarios.

---

### 5. BDD Test Infrastructure Rules

#### 5.1 Shared Infrastructure: `bdd-infra` Crate

The `crates/bdd-infra` crate provides shared process lifecycle management for all
services' BDD and integration tests. It eliminates per-service duplication of
binary discovery, spawning, port parsing, and graceful shutdown logic.

**Key types (default feature set):**

- `ServiceHandle` — spawns a service binary, follows the port it announces on
  stdout (`port()` and `base_url()` read the latest), provides `stop()` for
  graceful SIGTERM shutdown, and drains stdout to prevent pipe deadlocks. It
  refuses a service that bound every interface unless started with
  `start_on_every_interface`
  ([§5.17](#517-a-service-under-test-binds-127001)). It
  forwards the service's stderr to the test log, and `stderr_lines()` returns
  what has arrived so far, styling stripped, for a step that waits on
  something the service logged (poll for it: a line arrives through a pipe
  and a task). On
  `Drop`, it kills a still-running service outright (SIGKILL), so no
  shutdown path runs and no `.profraw` is written: a suite's teardown
  awaits `stop()` instead (§5.2). Drop sends no graceful signal first,
  because a kill that lands while the service is exiting can cut its
  rewrite of the shared coverage pool file short, and one corrupt pool file
  fails the whole target's coverage merge. Its async starts spawn on the blocking
  pool, so a step that starts a service never blocks the poll loop
  ([§5.7](#57-never-block-in-a-step--the-whole-suite-shares-one-poll-loop)).
- `BoundPort` — the port a service announced last, from
  `ServiceHandle::bound_port()`; it follows the same announcements, for state
  kept apart from the handle (the setup-page and TLS helpers hold one).
- `follow_bound_port()` — the stdout reader behind `ServiceHandle`, standalone
  for a test that spawns its own child; `parse_port_after()` is its one-shot
  form for a third-party binary's own wording.
- `run_once_async()` / `run_once()` — run a binary once (a `doctor` subcommand,
  a `--help`) and reap its output. Steps use the async form; see
  [§5.7](#57-never-block-in-a-step--the-whole-suite-shares-one-poll-loop).
- `tls_auth::shared_pki()` — the suite's throwaway CA, service certificate and
  credential pair, generated once per test process on the blocking pool. Steps
  call this, never `PkiFixture::generate` directly; see
  [§5.7](#57-never-block-in-a-step--the-whole-suite-shares-one-poll-loop).
- `restart_relay::RestartRelay` — a loopback port the test holds for a
  whole scenario, in front of a service process it stops and starts again:
  `forward_to(port)` after each start, `refuse()` before each stop. See
  "A service a scenario stops and brings back" below.
- `scratch::new_dir(prefix)` — a fresh scratch directory named
  `<prefix><random>`, deleted with its contents when the returned `TempDir`
  guard drops. Created under Bazel's per-action `TEST_TMPDIR` when that is set
  and the system temp directory otherwise. Every path a test writes for a
  child process to read comes from this; see the rule below.

**Test scratch paths are unique by construction, not by naming.** Anything a
test writes for a service under test to read — a config, a ConformU settings
file, a data directory — belongs in a `bdd_infra::scratch::new_dir(prefix)`
directory. The shape to avoid is `std::env::temp_dir().join("<fixed name>")`:
two processes running that test on one machine (two worktrees, a `cargo test`
beside a `bazel test`, `--runs_per_test`, a re-run overlapping a straggler)
are handed the same directory, write the same files into it, and whichever
finishes first deletes the other run's config out from under a live child
process. Naming the directory after its service makes that rarer, not
impossible — and these files get written by copy-paste, so the next test
inherits the name along with the bug. The `TempDir` guard also covers the
early returns a `?` takes, which a `remove_dir_all` at the end of the test
body never reaches; the runs whose leftovers matter are exactly the ones that
failed. The root matters as much as the name: Bazel re-points `TEST_TMPDIR`
only and leaves `TMPDIR`/`TMP`/`TEMP` pointing at the machine-wide temp
directory, so a path built from `temp_dir()` escapes the per-action tmpdir
Bazel wipes between runs and accumulates on the machine instead.

**Labeled stderr forwarding.** Every spawned child's stderr (where every
service's `tracing` output goes) is captured and re-printed line-by-line,
prefixed with a `<package>#<seq>` label unique to that spawn — e.g.
`[sentinel#3] ...`, the number counting the test process's `ServiceHandle`
spawns. Cucumber runs up to 64 scenarios concurrently by default,
and most feature files aren't tagged `@serial`, so many same-named service
instances (several scenarios each discovering a stub as, say,
"plate-solver") can be alive at once, each its own child process. Without a
label, their stderr lines merge into one shared, unattributed stream and a
reader (or an agent) cannot tell which lines belong to which instance:
several concurrent instances' logs, interleaved, read as one service that
never stops being unhealthy. When debugging BDD/CI output, `grep` for one
instance's label to isolate its full lifecycle from the merged stream.

**Optional `rp-harness` feature** — adds the higher-level helpers needed when a
test spawns `rp` alongside OmniSim and/or an event plugin:

- `OmniSimHandle` — per-test-process Alpaca simulator shared across that
  process's scenarios. Spawned with the fork's `--multi-instance` flag on
  port 0 — OmniSim picks its own port and the harness reads it from
  Kestrel's `Now listening on:` line (`docs/references/omnisim.md`
  § "Binding port 0") — with a private settings dir (the fork's
  `OMNISIM_SETTINGS_DIR` env var — works on every OS, unlike
  `XDG_CONFIG_HOME`, which .NET ignores on macOS), so concurrent test
  processes (parallel Bazel suites, `rp:bdd` shards, a dev OmniSim on the
  default port) never contend for one simulator or leak persisted profile
  settings into each other. The spawn also pins the .NET culture
  (`DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1`) so the seeded profile parses
  the same on a comma-decimal host as on an `en_US` runner, and gates on
  the device roster once OmniSim is healthy: an entry without a `UniqueID`
  fails the spawn with a panic that names the device and quotes OmniSim's
  startup exception, instead of letting rp's discovery fail for every
  device and the suite fail on downstream symptoms. See
  `docs/references/omnisim.md` § "Profile values are parsed with the
  current culture".
- `RpConfigBuilder` + `CameraConfig` / `FilterWheelConfig` /
  `CoverCalibratorConfig` — fluent builder that emits rp's JSON config.
- `start_rp`, `wait_for_rp_healthy`, `write_temp_config_file` — launch
  helpers.
- Everything the harness writes to disk — the configs those helpers write,
  and the default `session.data_directory` the builder mints when a
  scenario does not pin its own — lands in **one
  per-process scratch directory** with a random name component
  (`rp_harness/scratch.rs`, one `scratch::new_dir` call held for the
  process's lifetime). Paths are therefore unique across processes by
  construction, not by naming: the machine-wide temp directory is shared by
  every shard, every suite, and whatever ran on the image before, and a
  data directory left there by an earlier process — frames and the target
  store survive a stop by design — would be *reused* by any later process
  that happened to mint the same name, handing a scenario progress it never
  captured. Windows recycles PIDs freely enough for a `<pid>-<seq>` scheme to
  do exactly that. Scenarios that need a path across an rp restart still pin
  one explicitly (`with_data_directory`).
- `WebhookReceiver` — the in-process event-plugin stand-in.
- `McpTestClient` — persistent rmcp client for calling rp's MCP tools. Each
  `call_tool` / `list_tools` request is bounded by `MCP_CALL_TIMEOUT` (360 s):
  rmcp has no built-in client timeout, so if an rp tool handler hangs — a
  `do_capture` loop spinning on a failed `sky-survey-camera` exposure, say —
  the `await` would otherwise block forever and hold the CI job until its
  `timeout-minutes` cap. The bound is a backstop that fails such a scenario
  fast instead.

Turn the feature on **only** for tests that actually spawn rp. Services whose
BDD tests only need `ServiceHandle` (filemonitor, qhy-focuser, ppba-driver,
sentinel, …) should leave it off so they don't compile axum, reqwest, and
rmcp transitively.

**Optional `tls-auth` feature** — the shared TLS + HTTP Basic Auth test
fixture behind every service's `auth.feature`:

- `PkiFixture` — per-scenario throwaway PKI (generated CA + service
  certificate signed by it) plus a per-run generated password and its
  Argon2id hash. Because the password is random, no suite carries a
  hard-coded credential (CodeQL's `hard-coded-cryptographic-value` query
  stays quiet — no used-in-tests dismissal ritual). Accessors: `ca_path()` /
  `cert_path()` / `key_path()`, `https_client()` (a reqwest client trusting
  the CA), and the JSON fragments `tls_block()` / `auth_block()` /
  `server_block(port)`.
- `TlsAuthState` + `TlsAuthSmokeWorld` + `tls_auth_smoke_steps!` — the smoke
  suite in a box. The World embeds a `TlsAuthState`, implements the trait
  (base config JSON, launch mechanism, and — for non-Alpaca services — a
  `PROBE_PATH` override, usually `/health`), and invokes the macro in its
  `auth_steps.rs`; the feature file is the service-neutral `auth.feature`
  (copy dsd-fp2's). Its second scenario, the restart routes' refusal, uses
  the steps `service_restart_steps!` generates, so a service that is not an
  ASCOM driver leaves it out. Deep TLS/auth suites (ppba-driver,
  ui-htmx, …) keep their own scenario sets but build on `PkiFixture` and
  `wait_until_ready` instead of hand-rolled cert plumbing.
- `wait_until_ready` — the readiness probe: polls a URL until it answers
  200. Hand it `https://127.0.0.1:<port>`, never `localhost`
  ([§5.15](#515-a-test-dials-the-service-under-test-at-the-address-it-bound-not-localhost)).
  It sends the credential it is given. In a scenario that configures no
  auth, pass an empty username: the probe then sends no `Authorization`
  header, and its panic does not mention credentials. Attempts start
  500 ms apart until a 30 s deadline, and each waits at most 10 s for a
  response, so a peer that accepts and never answers fails the attempt
  instead of hanging the step. When the probe gives up, the panic names
  the scheme it dialled, the attempts and the time they took against the
  deadline, and the last outcome. That is a status with the peer address
  that sent it, the transport error with its causes, or `no response
  within 10s`.

**Doctor smoke (always available, no feature)** — the shared fixture behind
every service's `doctor.feature`
([doctor.md § The per-service subcommand](../services/doctor.md#the-per-service-subcommand)):
`DoctorSmokeState` + `DoctorSmokeWorld` + `doctor_smoke_steps!` in
`bdd_infra::doctor_smoke`. The World embeds the state, implements the trait
(`valid_config()` — a config JSON the service's own `deny_unknown_fields`
load accepts in full), and invokes the macro in its `doctor_steps.rs`; the
feature file is the byte-identical service-neutral `doctor.feature` (copy
ppba-driver's). The two scenarios spawn the suite's staged binary with
`doctor --json` and assert the clean-report and unknown-key contracts; the
runner's deep behavior is unit-tested in `rusty-photon-doctor-checks`.

**Setup pages (the `setup-pages` feature, on top of `tls-auth`)** — the
shared steps behind every service's `setup_pages.feature`
([rusty-photon-setup.md](../crates/rusty-photon-setup.md)):
`SetupPagesState` + `SetupPagesWorld` + `setup_pages_steps!` in
`bdd_infra::setup_pages`. The World embeds the state, implements the trait
(one accessor), and invokes the macro in its `setup_pages_steps.rs` beside its
own Given steps, which start the service in each shape and hand the state the
address and config file through `adopt_plain` or `adopt_tls_auth`. The When
and Then steps are service-neutral — opening either page, submitting it the
way its own form would (the rendered controls, the edit, the `Origin` of the
page itself or of another site), the reload wait, the file's contents at a
pointer, a field's error under `422`, the credential's absence from a page,
a page that only shows, saving a confirmation page again after its `409`
(as it stands, or with a bound credential's password typed to keep it), the
confirmation asking to remove a bound credential and the saved page that
stays on that removal,
the fields a service that restarts names as waiting for it —
so field names, values and statuses live in the feature file. `dsd-fp2`'s
suite is the reference. The camera drivers also invoke
`usb_devices_editor_steps!` for their Cameras section: checking or
unchecking a port's row, the mode, what a row says is served (also after
the reload), and the moves and dropped names a confirmation lists;
`svbony-camera`'s suite is the reference for those. A page's `textarea` is
submitted and read as a browser would (`dom::textarea`), so a driver whose
page edits a list of lines — `qhy-camera`'s wheel pages, its filter names —
drives it with its own steps on the same submit.

**Restart on request (the `setup-pages` feature too)** — the shared steps
behind every ASCOM driver's `restart.feature`
([rusty-photon-service-lifecycle.md § Restart on
request](../crates/rusty-photon-service-lifecycle.md#restart-on-request)):
`ServiceRestartState` + `ServiceRestartWorld` + `service_restart_steps!` in
`bdd_infra::service_restart`. The World embeds the state, implements the
trait (the state, the running service's `ServiceHandle`, and the port and
`PkiFixture` of the service as its auth scenarios start it), and invokes
the macro in its `restart_steps.rs`; the feature starts the service with the
suite's own steps, asks it to restart, and checks the `202` naming its own
process and the exit with code 75, read through
`ServiceHandle::wait_exit`. The close deadline's exit has the same code, so
the step also requires the line the runner logs only when the service has
closed in order. No service manager runs under test, so nothing starts the
service again. The macro also generates the steps of one scenario in the
suite's `auth.feature`: started with TLS and auth, the service refuses
both routes without the credentials, and the restart route with a wrong
password, with `401`, and once stopped its log shows no restart request.
The restart scenario requires that log line, so its text cannot change
without failing there. `ppba-driver`'s suite is the reference.

Under Bazel, BDD targets link the matching crate variant:
`//crates/bdd-infra:bdd-infra_tls_auth` (which carries `setup-pages` too), or
`:bdd-infra_rp_harness_tls_auth` when the suite also spawns rp.

```toml
# rp's own tests and any rp-client plugin's tests:
bdd-infra = { workspace = true, features = ["rp-harness", "tls-auth"] }

# Services whose tests only spawn themselves:
bdd-infra = { workspace = true, features = ["tls-auth"] }
```

**Convention: per-plugin BDD suites.** End-to-end tests for an orchestrator
(an MCP client of rp) or an event plugin live in that service's own
`services/<plugin>/tests/` tree, not
in `services/rp/tests/`. Each plugin owns a small world type that embeds the
handles it needs and calls `rp_harness::start_rp(&config)` — the helper
derives `RP_BINARY` from the package name, so nothing needs to know where
`services/rp/` lives on disk. This keeps rp's test run time bounded as more
plugins land — Bazel only re-runs the plugin test whose code (or deps) changed.

**Usage in test code:**

```rust
use bdd_infra::ServiceHandle;

let handle = ServiceHandle::start(env!("CARGO_PKG_NAME"), &config_path).await;
// handle.port() and handle.base_url() follow the port it announces
handle.stop().await;
```

The `env!("CARGO_PKG_NAME")` macro resolves to the calling service's package
name at compile time. `bdd-infra` derives the binary discovery env var from
it: `rp` → `RP_BINARY`, `ppba-driver` → `PPBA_DRIVER_BINARY`, etc.

A child that needs extra flags takes `start_with_args`; one that needs a
per-scenario **environment** takes `start_with_env` (e.g. sentinel's
`SENTINEL_SERVICE_MANAGER_DIR` stub seam — see
[sentinel.md §The test seam](../services/sentinel.md#the-test-seam-sentinel_service_manager_dir)).
Never `std::env::set_var` for a spawned child: scenarios run concurrently in
one process, so process-global env mutation races across scenarios.

`start`, `start_with_args` and `start_with_env` panic on a failed start, and
wait for the bound address with no deadline. `try_start`, `try_start_with_args`
and `try_start_with_env` take the same inputs, give the child 30 s to bind, and
return the failure as an error that carries the child's exit status. A test
that holds a lock across the start, as most `ConformU` tests do, should use one
of the `try_` forms. There, a panic would poison the lock, and a child that
never binds would hang the test until the Bazel timeout. A service that binds
every interface makes either form panic
([§5.17](#517-a-service-under-test-binds-127001)): that is a fault in the
test's config, which only an edit fixes, not a failed start a test can handle.

**Binary discovery order:**

1. Explicit env var `{PACKAGE_UPPER_SNAKE}_BINARY` (e.g., `FILEMONITOR_BINARY=/path/to/bin`).
   A set override is used as given, even when nothing is at that path: a stale
   one fails the spawn loudly, naming the path, rather than letting steps 2-3
   quietly test some other build.
2. `$CARGO_TARGET_DIR/debug/<pkg>` (or `$CARGO_LLVM_COV_TARGET_DIR/debug/<pkg>` under
   `cargo llvm-cov`) when either env var is set. If `CARGO_BUILD_TARGET` is also set,
   the triple is inserted: `.../<triple>/debug/<pkg>`. When one of these env vars is
   set we look **only** there — falling through to step 3 could silently pick up a
   stale, non-instrumented binary and skip coverage data collection.
3. Walking up from the current directory looking for `target/debug/<pkg>`,
   **stopping at the enclosing cargo workspace root** (a `Cargo.toml` with a
   `[workspace]` table). `cargo test -p <pkg>` runs tests with the cwd at the
   package dir, so the workspace `target/` is typically one level up.

If none match, the call panics with a diagnostic pointing at the fix.

**Why the walk stops at the workspace root.** A checkout nested inside
another — a git worktree at `<repo>/.claude/worktrees/<name>` — would
otherwise climb out and spawn the *outer* checkout's binary when nothing is
built inside the worktree. That binary is stale by however long ago the main
checkout was last built, so a `cargo`-run suite would pass green while
exercising another branch's code: no error, no warning, and goldens
regenerated from it silently wrong. Stopping at the workspace root turns
that into the pre-build panic below. `bazel test` is not exposed — it sets
`<PKG>_BINARY` (step 1) — so this is a `cargo`-run-from-a-worktree hazard
specifically. A cargo BDD run in a fresh worktree that panics for a binary
you did not expect to need is the walk doing its job: build the binary there.

**Pre-build requirement.** BDD tests do not compile the service binary
themselves. Under `bazel test` the binary is built automatically as a BDD-target
dependency, with the right features (e.g. `ppba-driver`'s `mock` hardware) wired via
its deps:

```
bazel test //services/<pkg>:bdd          # builds the binary as a dep
bazel test //...                          # BDD suites run by default (result-cached)
```

A local `bazel build //...` pre-builds the affected packages; the nightly
`.github/workflows/test.yml` builds the full workspace.

**Port discovery:** All services print `bound_addr=<host>:<port>` to stdout when
they bind. The parser looks for `bound_addr=` in any line (the human-readable
prefix before it can vary per service), and keeps reading for the life of the
child: a service on port 0 that binds again — a reload, a camera rebuilding its
server after a re-scan — announces its new port, and `ServiceHandle::port()`,
`base_url()` and the setup-page and TLS helpers all move to it. A client a
step built for the old port does not move: take a new one from the new port.

**Picking a port a child process will bind.** Default to the announced-port
pattern above: let the child `bind(0)` and print what the kernel gave it. A
service that rebuilds its own server is no exception: the rebuild announces
its new port, and the harness follows it. When a test genuinely has to know the
port *first* — because the port is an input to the API under test, because
the test needs a port with **nothing** listening, or because the child cannot
bind port 0 and report the port it got — take it from a reserved
band **below the platform's ephemeral floor** (32768 on Linux, 49152 on
Windows and macOS), entered at a per-process start so concurrent test binaries
do not march in step. That makes a collision rare, not impossible: two
processes whose starts coincide still walk the band together, and the connect
probe cannot see a port the other has reserved but not yet bound, so each
reserved port is a small race the announced-port pattern does not have.
`bdd_infra::reserved_test_port_async()`
is the shared helper for suites built on `bdd-infra` (zwo-focuser's suite
takes the port it pins on the command line from it). It probes on the
blocking pool, and has no synchronous form outside
the crate, because a probe is a wait
([§5.7](#57-never-block-in-a-step--the-whole-suite-shares-one-poll-loop)).

Do **not** probe by binding `:0` and releasing it. Two things go wrong:

- The port comes from the range the OS hands to every other `bind(0)` and
  every outgoing connection on the host, in this process and in every other,
  so a server or a client started concurrently can be given that port between
  the probe and its use. The window lasts until the child binds, and a child
  can take seconds to get there: Pebble generates its CA first.
- The probe's own listener is duplicated into any child a sibling thread forks in
  that instant, and survives the probe's close until that child execs. So the
  probe can hand back a port that still answers — measured at ~6% of probes in
  an integration suite whose tests each spawned a mock server child. **Probe by
  connecting instead**: a refused connect is the same "nobody is there" answer
  and leaves nothing behind.

A test that dials the refused port itself, rather than handing it to a
child, does not need the band: it holds a port of its own, the local port
of a loopback connection it keeps open, where nothing listens. A socket
that is only bound holds a port too, but a connect to it is not refused on
macOS, whose TCP drops a SYN that reaches a socket neither listening nor
connected and sends no reset: the connect waits out its timeout.
`a_refused_connect_is_an_open_error` in
`crates/rusty-photon-shared-transport/tests/tcp.rs` is the reference.

A child that cannot bind port 0 and report the port it got is told a band
port. Pebble's harness is one such case: Pebble and `pebble-challtestsrv`
both log the address they were configured with, `127.0.0.1:0` included, never
the port they bound, so the harness takes their three ports from
`reserved_test_port_async` ([§5.6](#56-pebble-end-to-end-acme-scenarios-in-doctors-suite)).
ui-htmx's browser harness tells `safaridriver` one the same way (§10.4).
Every other child binds port 0 and prints its port — our services, OmniSim,
geckodriver (`--port 0`, from 0.34) — or, as `WebKitWebDriver` does, binds
port 0 and leaves the harness to read the port its process listens on, and
that is the pattern to reach for
([§5.12](#512-a-stub-the-code-under-test-dials-by-name-must-own-the-port-in-both-address-families)).

A probed port needs a retry on fresh ports for the lost race, and that retry is
worth exactly as much as the readiness check that fires it. A check that asks
only "does something answer?" is passed by another process's server of the
same kind holding the port, so the retry never fires and the harness adopts a
stranger. Each check has to ask for something only this start's child has —
Pebble's are the model ([§5.6](#56-pebble-end-to-end-acme-scenarios-in-doctors-suite)).
And it has to cover **every** endpoint the child was handed a port for, not
just the one easiest to poll: a child that survives a lost bind, serving its
other listeners as if nothing happened, otherwise sails through readiness and
fails in the middle of a scenario, long past the point where picking another
port was still possible.

**A service a scenario stops and brings back.** A client that keeps one
address across the restart (sentinel polling filemonitor, rp reconnecting
to a device service) needs that port held through the gap, never released
and rebound: concurrent test binaries take a port freed between a stop and
a restart often enough to fail a scenario on a healthy tree, and the
restarted service then fails its bind. So the test owns the socket the
client dials, for the whole scenario. An in-process stub serves on it and,
while stopped, accepts each connection and drops it unanswered
(`rp_harness/held_port.rs`). A service process binds port 0 on every start
behind a `bdd_infra::restart_relay::RestartRelay` the test holds, which
forwards each connection to the service's current port and drops each one
while the service is stopped: sentinel's filemonitor and session-runner's
rp run behind one. The relay's port exists before the service starts, so
it also serves a client that has to be configured first, with no band
port: every tool provider a suite starts before rp (calibrator-flats',
focus-model's, and session-runner's focus-model) names rp's relay.

The same relay stands in for a service that is down from the start and
comes up later at the address its client was given. A band port held with
nothing listening until then is the same race, since another process can
take it first: planetarium-bridge's "rp is unreachable" names a relay that
drops every connection instead, and "the stub rp comes up at the
configured rp address" starts the stub on port 0 behind it.

#### 5.2 Entry Point Structure

Each service's BDD tests follow this structure:

```
tests/
  bdd.rs                    # Entry point (harness = false)
  bdd/
    world.rs                # World struct + helpers
    steps/
      mod.rs                # pub mod for each step file
      connection_steps.rs
      ...
  features/
    connection_lifecycle.feature
    ...
```

Services that spawn rp (plugin workflows) import shared helpers from
`bdd_infra::rp_harness` directly — there is no `steps/infrastructure.rs`
re-export layer.

The `bdd.rs` entry point uses `#[path = "..."]` imports because test crate roots see siblings, not children.

**BDD tests that spawn child processes** (i.e. use `ServiceHandle`) **must** use the
`bdd_infra::bdd_main!` macro instead of a hand-written `#[tokio::main] async fn main()`.
The macro expands to an empty `fn main() {}` under Miri, because Miri does not
support the `pidfd_spawnp` FFI that tokio uses for process spawning on Linux.
A suite that runs purely in-process does not need the macro for Miri's sake;
every `tests/bdd.rs` in the tree uses it.

```rust
#[path = "bdd/world.rs"]
mod world;

#[path = "bdd/steps/mod.rs"]
mod steps;

bdd_infra::bdd_main! {
    use cucumber::World as _;
    use world::MyWorld;

    MyWorld::cucumber()
        // A step with no definition fails the run — see §2.9.
        .fail_on_skipped()
        .after(|_feature, _rule, _scenario, _finished, maybe_world| {
            Box::pin(async move {
                if let Some(world) = maybe_world {
                    if let Some(handle) = world.service_handle.as_mut() {
                        handle.stop().await;
                    }
                }
            })
        })
        .run_and_exit("tests/features")
        .await;
}
```

If your `World` holds an `McpTestClient` (or any other long-lived
streaming client), the `after` hook needs an extra step to avoid silently
losing BDD coverage — see [§5.4](#54-drop-mcp--streaming-clients-before-stopping-the-service).

#### 5.3 Register in Cargo.toml

```toml
[dev-dependencies]
bdd-infra = { workspace = true }

[[test]]
name = "bdd"
harness = false
```

No per-service metadata is required — `bdd-infra` derives everything from the
package name passed to `ServiceHandle::start`.

#### 5.4 Drop MCP / streaming clients before stopping the service

**Critical for coverage.** If your `World` holds an `McpTestClient` (or any
client that keeps a long-lived HTTP/streaming connection to a child service),
you **must** drop it *before* calling `ServiceHandle::stop()` in the cucumber
`after` hook. Otherwise the service hangs in graceful shutdown, gets SIGKILLed
after `stop()`'s 5-second timeout, and skips its `atexit` handlers — which
means **no `.profraw` is written and BDD coverage is silently lost**.

The mechanism: `rmcp`'s `StreamableHttpClientTransport` opens a long-lived
HTTP request to the server's `/mcp` endpoint. axum's
`with_graceful_shutdown` waits for in-flight connections to close before
returning. As long as the client is alive, the connection stays open, axum
never returns, the service can't run `atexit`, and SIGKILL claims the process
along with its in-memory LLVM coverage counters.

```rust
bdd_infra::bdd_main! {
    use cucumber::World as _;
    use world::MyWorld;

    MyWorld::cucumber()
        .after(|_feature, _rule, _scenario, _finished, maybe_world| {
            Box::pin(async move {
                if let Some(world) = maybe_world {
                    // Drop streaming clients FIRST so the server's graceful
                    // shutdown can complete. Skipping this turns BDD
                    // subprocess coverage silently into 0%.
                    world.mcp_client = None;
                    if let Some(handle) = world.service_handle.as_mut() {
                        handle.stop().await;
                    }
                }
            })
        })
        .filter_run_and_exit("tests/features", |_, _, _| true)
        .await;
}
```

The same applies to any other long-lived client connection (custom WebSocket
transports, gRPC streams, etc.) — drop the client before stopping the
service it talks to.

**When this does NOT apply:** plugin BDD harnesses like `calibrator-flats`
where the MCP client lives *inside* the plugin's child process (talking to
rp), not in the BDD test process. Those harnesses just stop the plugin
first, then rp — when the plugin shuts down it closes its own MCP client
gracefully, freeing rp's connection.

**How to spot a regression of this issue:** rp's `mcp` module (or any
tool-dispatch module) shows much higher coverage from unit tests than from
BDD — e.g. a big gap between BDD-only coverage and combined coverage.
Confirm by re-running BDD with `bdd_infra=debug` added to the log filter
and stderr captured — `RUST_LOG=info,rusty_photon_tls=debug,bdd_infra=debug`
for a `cargo test` run, and the same value through
`--test_env=RUST_LOG=…` under Bazel, whose test actions see only the
variables `.bazelrc` or the command line forwards, besides Bazel's own.
The base level is `info`, not the suite default's `warn`, because the
services under test inherit `RUST_LOG`: `info` is the level they start
at without it, so a scenario that waits for one of their `info!` lines
(the restart scenarios' `restart requested:`) still sees it.
`ServiceHandle::stop` logs `<service> did not exit after SIGTERM, forcing
it down with SIGKILL` at `debug!` for every forced stop (`CTRL_BREAK_EVENT`
and `TerminateProcess` on Windows). A count > 0 means the lifecycle
ordering is wrong somewhere.

#### 5.5 Reset OmniSim devices in the `before(scenario)` hook

**Critical for isolation.** OmniSim is a per-process singleton — every
scenario shares the same simulator instance, so device state (mount
position, AtPark/Tracking, cover position, calibrator brightness, filter
slot, focuser position, camera config) leaks from scenario N into
scenario N+1. A mount one scenario leaves synced into a position it cannot
slew out of hangs the next scenario's park (`mount.feature`): OmniSim never
drives through a forbidden zone, so `AtPark` never flips
([omnisim.md § Telescope](../references/omnisim.md#telescope)). Every
device class leaks the same way.

The pattern is to call `OmniSimHandle::reset_all_devices()` from a
cucumber `before(scenario)` hook. The helper issues sequential
`PUT /simulator/v1/{class}/{n}/restart` requests to OmniSim's private
restart endpoint for each of the ten device classes OmniSim serves
(`telescope`, `camera`, `filterwheel`, `focuser`, `covercalibrator`,
`safetymonitor`, `switch`, `rotator`, `observingconditions`, `dome`); see
`crates/bdd-infra/src/rp_harness/omnisim.rs`. Each PUT also takes a
process-wide mutex, so hooks of concurrently-running scenarios never
have more than one restart in flight — OmniSim's restart handler
mutates unsynchronised static state, and concurrent restarts corrupt
its device list (a `null` entry in `configureddevices`) or deadlock it
outright. Total per-scenario overhead is ten localhost round-trips, each
a matter of milliseconds when the runner is healthy. That is the typical
case, not a bound: when a dependency bump invalidates the graph and every
BDD suite re-executes cache-cold at once, individual restarts take seconds
on a Windows runner. Each PUT is therefore sent with a deliberately
generous `RESET_ATTEMPT_TIMEOUT`, and only a **connect** failure — where
the request provably never reached the simulator — is retried. A timeout
is not: it means the client stopped waiting while the server may still be
mid-reload, and replaying onto that is the concurrent-restart overlap the
serializer mutex exists to prevent. A reset that fails anyway panics the
hook and fails the shard, and the message carries reqwest's full
`source()` chain so a refused connection (the simulator is gone) reads
differently from a blown deadline (it is alive but slow). Before the singleton has been initialised the helper is
a no-op: the test process hasn't spawned its OmniSim yet, and the
private instance `OmniSimHandle::start()` eventually spawns is fresh
by construction (pre-existing instances are never reused). The hook
is safe to wire up unconditionally.

```rust
MyWorld::cucumber()
    .before(|_feature, _rule, _scenario, _world| {
        Box::pin(async move {
            if let Err(errors) =
                bdd_infra::rp_harness::OmniSimHandle::reset_all_devices().await
            {
                panic!("OmniSim device reset failed: {}", errors.join("; "));
            }
        })
    })
    .after(/* ... */)
```

A device class OmniSim adds with the same `/restart` endpoint shape gets
its `reset_X` helper call in `reset_all_devices` too, so contributors get
the isolation for free.

**Why scenarios that touch OmniSim must serialize.** A `before(scenario)`
reset that disconnects the shared simulator's devices is unsafe to
issue while another scenario is mid-flight against the same singleton —
scenario N+1 would yank Connected back to false out from under scenario
N's `StartExposure`. Two scenarios on the simulator also share each of its
devices: an exposure one starts clears the frame the other has yet to
download, which then fails with "There is no image available".
cucumber-rs draws at most one `@serial` scenario
at a time and refuses to drain Concurrent scenarios while a Serial
scenario is queued, so tagging every OmniSim-touching feature with
`@serial` (file-level) is sufficient. Look at
`services/rp/tests/features/*.feature` and
`services/calibrator-flats/tests/features/*.feature` for the expected
pattern: a single `@serial` tag on the line above `Feature:`. Adding
a new feature that touches OmniSim? Tag it `@serial` too. (Some
other features are tagged `@serial` for their own reasons — auth
tests share an Argon2id keying constant — so don't take tagging as
evidence one way or the other about OmniSim. The TLS / ACME features
are deliberately untagged: their scenarios use per-scenario temp
dirs and never touch OmniSim devices. Note cucumber refuses to
drain Concurrent scenarios while `@serial` ones are queued, so all
untagged scenarios launch simultaneously once the serial queue
empties — their before-hooks fire as one burst, which is why the
restart PUTs are serialized process-wide.)

**Parallelism comes from processes, not from dropping `@serial`.**
Every BDD test process owns a private OmniSim
(`--multi-instance` + a port it picks itself + per-instance settings dir), so
the wall-clock lever is more processes, each with its own simulator:
the OmniSim suites (every target tagged `resources:omnisim:1`) run
concurrently under Bazel, and a suite whose `rust_test` target sets
Bazel's `shard_count` is split further, into that many shard
processes. To shard a suite:
(1) set `shard_count` on its `rust_test` target, and (2) route its
cucumber filter through
`bdd_infra::sharding::scenario_in_current_shard(feat.path.as_deref(),
&feat.name, sc.position.line)` — `bdd_main!` already advertises
sharding support to Bazel. Skipping step 2 silently makes every shard
run the whole suite.

Step 2 is what does the work, and it is **not Bazel-specific**:
`bdd_infra::sharding` reads plain `TEST_SHARD_INDEX` /
`TEST_TOTAL_SHARDS` env vars and degrades to "run everything" when they
are absent or malformed, so any runner can drive the same partition.
`test.yml`'s Cargo safety net does exactly that via
[`bdd-sharded`](../../.github/actions/bdd-sharded): one
`cargo test --locked --workspace --all-features --test bdd --no-run
--message-format=json` build, then the resulting binaries run directly
as parallel streams
(`BDD_PACKAGE_DIR` supplies the chdir cargo would otherwise do), with
the shard env set only on the streams whose suite honours it. That
shape avoids two traps. Setting the shard env for a *workspace*
`cargo test` makes the suites that ignore it run in full in every shard.
And re-invoking `cargo test -p <pkg>` per stream resolves a different
feature unification than the workspace build, so each stream rebuilds
dozens of crates while holding cargo's exclusive build-directory lock —
the streams then serialize on each other instead of running in
parallel. Scenarios are partitioned by a stable hash of
(feature file name, scenario line), and `@serial` still applies within
each shard, which is exactly the scope it protects — one process's
shared instance. This holds on every OS: profile-store isolation uses
the fork's `OMNISIM_SETTINGS_DIR` (release `v0.5.0-467.2`), which
re-roots OmniSim's profile store per instance on all platforms — the
default store is not redirectable on Windows or macOS, and a shared
store leaks persisted settings (e.g. the telescope site) between
concurrently running suites.

#### 5.6 Pebble: end-to-end ACME scenarios in doctor's suite

Doctor's `@pebble`-tagged scenarios run the real `instant-acme` order
flow against [Pebble](https://github.com/letsencrypt/pebble) (Let's
Encrypt's official ACME test server) plus its `pebble-challtestsrv` DNS
sidecar — the only coverage of the ACME network path that is not a mock
(see `docs/services/doctor.md` §Renewal). The harness lives in
`services/doctor/tests/bdd` (single consumer — not `bdd-infra`): each
scenario spawns a private Pebble on reserved test ports with a
`rusty_photon_tls::test_cert`-minted certificate for its HTTPS endpoint,
points Pebble's validating resolver at the sidecar, and drives the
doctor binary with `--directory-url`/`--acme-root`.

Neither binary can bind port 0 and report the port it got, so those ports
come from the reserved band (§5.1), probed at once since each refused
connect takes about 2 s on the Windows CI runner. A start is provisional
until proven. The band keeps the ports out of the range every `bind(0)` and
every outgoing connection on the host draws from, and the per-process
cursor keeps two of the suite's starts apart, but another process using the
band can still hold one, so each of the three endpoints a scenario uses has
to show something only this start's children have:

- the ACME directory answers through a client that trusts only the CA
  minted for this start;
- the sidecar's DNS listener answers an A query, on both transports, with
  an address minted for this start (challtestsrv's `-defaultIPv4`; doctor's
  challenges are DNS-01, which ask only for TXT records, so nothing
  connects to it);
- a TXT record set through the challtestsrv management API comes back from
  that DNS listener. The record goes under a name minted for this start
  too: challtestsrv keeps every value set for a name and serves the oldest
  first, so on a shared name another start that reached this sidecar's
  management API first would shadow this start's own record.

Pebble's own management listener is not configured at all: doctor never
uses it, and without a `managementListenAddress` Pebble opens none. A
sidecar check that gets an answer the sidecar never gives ends the attempt
at once, since challtestsrv never retries a lost bind. Such an answer is a
DNS port reply that is not DNS or carries another address, an HTTP error
from the management port, or a record that port took but the DNS port
does not serve. Anything else, such as a refused connection or silence,
gets 30 s.
Either way the harness retries the whole start on fresh ports, three
attempts before it panics with both children's logs.

The sidecar's two checks are the ones the directory cannot stand in for.
challtestsrv does not exit when it loses a bind, DNS or management: it logs
`listen tcp 127.0.0.1:<port>: bind: address already in use` and goes on
serving the other listener. An HTTP-only readiness check then calls the
pair ready, and a lost DNS bind surfaces instead as an ACME failure
mid-scenario — `Error retrieving TXT records for DNS challenge ("dial tcp
127.0.0.1:<port>: i/o timeout")`, an `unauthorized` order error whose port
number means nothing to a reader looking at the ACME code. The DNS check is
a real query on **both** transports, because TCP and UDP are separate port
spaces and the sidecar binds one listener on each: a TCP squatter leaves
the UDP half answering perfectly. The band's probe connects over TCP only,
so this check is also the only one that catches a UDP holder of the DNS
port.

Two environment variables locate the binaries, mirroring
`OMNISIM_PATH`: **`PEBBLE_PATH`** and **`PEBBLE_CHALLTESTSRV_PATH`**
(both forwarded into Bazel test actions via `--test_env` in `.bazelrc`).
Unlike OmniSim they are **optional on a dev box**: when either is unset,
the suite skips the `@pebble` scenarios and prints a loud
`skipping N @pebble scenarios` notice — the rest of doctor's suite runs
normally, so a box without Pebble stays green while never *silently*
under-testing. Pebble backs six scenarios in one suite, so making it a
hard prerequisite of every local `bazel test //...` would cost more than it
buys.

**In CI that skip is a failure.** `.bazelrc` sets
`test:ci --test_env=RUSTY_PHOTON_REQUIRE_PEBBLE=1`, and the suite's entry
point turns missing locators into a panic naming how many scenarios the
run would have dropped. Every workflow that runs doctor's suite provisions
the binaries (`.github/actions/install-pebble`, pinned + SHA-verified like
install-omnisim), so the guard fires only when an install step breaks, a
workflow forgets it, or a new runner can't fetch the release, which is
exactly when a skip notice in a green log would go unread.

To run them locally: **`bazel run //.github/actions:install -- pebble`**
downloads and SHA-verifies the same pinned release into `~/.local/opt/pebble`
(`--prefix` to choose elsewhere) and prints the two exports to add to your
shell profile. It runs the CI action's own module, so the version and its
pins live in one table, `.github/actions/install-pebble/pebble.mjs`, and a
mismatch fails closed for both.

#### 5.7 Never block in a step — the whole suite shares one poll loop

Cucumber drives every scenario as a `LocalBoxFuture` in a **single**
`FuturesUnordered`, polled by the one task `bdd_main!` hands to
`Runtime::block_on`. Up to 64 scenarios are in flight there (cucumber's
default), and they are concurrent, not parallel: whatever a step does
synchronously, the other 63 scenarios wait through.

That makes a blocking wait inside a step — most often waiting on a child
process — cost far more than the step it sits in. While it runs:

- no other scenario is polled, so their in-process test servers stop
  answering and their timers fire late;
- steps elsewhere fail with transport errors and timeouts that read like
  product bugs. `rusty-photon-tls`'s server bounds how long a connection
  may make no progress and drops it when the bound passes, so a client
  starved past that bound sees a bare `ConnectionAborted` with nothing
  wrong on either side;
- the suite loses its concurrency: wall time becomes the *sum* of every
  blocking wait. Doctor's suite spends most of its steps running the
  doctor binary: measured with those waits on the poll loop it takes
  20.6 s locally against 3.9 s off it, and 160.8 s against 5.7 s with each
  spawn slowed to 900 ms to emulate a contended 4-vCPU Windows runner.

So: **`bdd_infra::run_once_async` in a step, never `run_once`** (the
synchronous form is for plain `#[test]`s, which have no runtime to yield
to), and any other blocking wait belongs on the blocking pool:
**`bdd_infra::off_loop(|| ...)`** runs a closure there and re-raises its
panic with the closure's own message.
`tokio::task::block_in_place` is *not* a fix here — it hands a worker's
queue to a replacement thread, and the poll loop being starved is not on a
worker.

A wait does not have to look like one. A port probe is a loopback
`connect()` that is meant to be refused, and on the Windows CI runner each
refusal takes about 2 s. Probing once from a step on the loop, a suite's
scenarios that probe a port start their services 2.00 s apart, while its
scenarios that probe nothing start theirs milliseconds apart. The
poll loop stands still for each of those 2 s, and every other scenario's
health wait runs out with its service up and connected: in the measured
run, 48 of 58 scenarios failed on a service that had done nothing wrong.

So synchronous work a scenario does goes through `off_loop`: steps take a
port from **`bdd_infra::reserved_test_port_async`**, `ServiceHandle`'s
async starts find their binary and spawn their process there (the lookup
stats files and reads `Cargo.toml`, and process creation is a synchronous
call a loaded host makes slow), a binary run to its exit goes through
`run_once_async`, and doctor's Pebble harness mints its certificates and
spawns its pair there for every `@pebble` scenario.

Off the loop, spawns run in parallel on pool threads, where the loop
would run them one at a time, so every process creation in a test process
takes one lock: **`bdd_infra::with_spawn_lock(|| cmd.spawn())`** in
synchronous code (a closure under `off_loop`, a plain `#[test]`), and
**`bdd_infra::with_spawn_lock_async(|| cmd.spawn()).await`** in async code,
which waits without blocking the loop (the synchronous form panics there).
On targets without `pipe2` and `SOCK_CLOEXEC` (macOS among them) std makes
a descriptor in two steps, creating it and only then marking it
close-on-exec, for a child's stdio pipes and for every socket alike. A
fork that lands in between inherits it: a stray pipe write end keeps a
child's stdout from ever reaching EOF. So the lock orders process creation
against other process creation. It covers the spawn alone, never the
child's life, a wait or a binary lookup.
`ServiceHandle`, `run_once`, doctor's Pebble pair, OmniSim, ConformU,
the browser harness's WebDriver server and bdd-infra's own unit tests all
take it.

That is all it orders. A socket made at the instant of a fork
(a step's stub listener, a reqwest connection, on the poll loop or a runtime
worker) can still be inherited on macOS: std's `Command` does not expose
`posix_spawn`'s close-every-other-descriptor default, so no lock in
bdd-infra closes that window.

Three spawns stay on the loop, each rare, taking the lock's async form:
OmniSim's `spawn_once` (once per test process), ConformU (run by plain
`#[tokio::test]`s, not by cucumber), and ui-htmx's WebDriver server (once
per `@browser` scenario, in an opt-in suite). OmniSim must stay: it is spawned with Linux's
`PR_SET_PDEATHSIG`, which ties the child to the *thread* that forked it,
and a blocking-pool thread retires once it has sat idle, taking the child
with it mid-scenario. Anything spawned that way does not go through
`off_loop`.

CPU-bound setup counts as blocking, not just waiting on a child. The TLS
fixture is the standing example: a CA keypair, a service keypair, a
signature and an Argon2id hash — which exists to be expensive, and which
`bazel test` builds unoptimised. Call
**`bdd_infra::tls_auth::shared_pki`, never `PkiFixture::generate`**: it
runs that work on the blocking pool *and* once per test process rather
than once per scenario, since a suite's scenarios all want the same
throwaway PKI. Reach for the same shape whenever setup is both expensive
and identical across scenarios.

This rule is about *hashing*. Verification is cheap since rp-auth
memoises verdicts and runs the KDF off the worker threads: a service
under test pays one Argon2id verify per distinct credential it is shown
(unoptimised, ~0.3 s on an x86 runner), and every repeat is a
microsecond hit. Two things follow for a suite: a scenario that fires
concurrent *cold* requests with *different* credentials at one service
queues them behind a single KDF permit with a 1 s bound, after which the
later ones are answered `503` rather than `401`, so do not assert `401`
on a wrong-password request raced against another credential's first
request; and a wrong-password assertion repeated within 5 s is answered
from the negative memo without a KDF, so it cannot be used to measure
verification cost.

The same reasoning applies to a helper a step calls: make it `async` all
the way down rather than blocking one level lower.

#### 5.8 What a BDD suite logs

`bdd_main!` installs a `tracing` subscriber (`bdd_infra::init_test_tracing`)
filtered to `warn,rusty_photon_tls=debug`, overridable with `RUST_LOG`.

Services under test are child processes whose stderr the suite already
forwards labelled (§5.1), so this subscriber only ever sees library code
running **in** the test process. It is deliberately near-silent, with one
exception: `rusty-photon-tls`'s server answers a connection it cannot
serve by dropping it and saying why at `debug!`, which is otherwise the
one failure the client cannot report — it just sees the socket die. Keep
new defaults to that bar: something a failing step cannot explain without.

#### 5.9 Steps that poll a service over HTTP must tolerate a failed fetch

[§5.7](#57-never-block-in-a-step--the-whole-suite-shares-one-poll-loop) is
the reason a loopback request from a step can stall for seconds: a
blocking step freezes the one poll loop every scenario shares, and an
in-flight response that had already delivered its headers sits unread
until the loop resumes. Concurrency compounds it — up to 64 scenarios,
most suites spawning a service process each, several suites at once via
`--local_test_jobs` (`HOST_CPUS*1.25` on the 3-core macOS runners,
`HOST_CPUS` on the 4-vCPU Windows ones).

Fixing the blocking step is the cure; this section is the client side of
the same problem, and it holds regardless. Four rules for any step helper
that reads service state over HTTP (a `/debug/v1/*` introspection
endpoint, a health probe, a status poll):

1. **Retry the fetch, not just the assertion.** A helper that polls for
   a condition but panics on the first transport error is only half
   resilient — and the half it is missing is the one a starved poll loop
   exercises. Poll against a wall-clock deadline and treat a failed
   fetch as "not yet", keeping the last error so the final panic can
   report it. Distinguish *the condition never became true* from *the
   endpoint never answered*: they point at completely different bugs,
   and conflating them sends the next reader hunting for a product
   defect that isn't there.
2. **Share one client, and size its timeout for a starved runner.**
   `reqwest`'s `Client::builder().timeout(..)` is a whole-request
   deadline covering connect, headers *and* body, so a request that
   spends its budget before the body arrives surfaces as a body-read
   timeout even though nothing about the body was slow — which is how
   this failure disguises itself. Build the client once per suite (a
   `OnceLock`, or a field on the world) rather than per call: a fresh
   client per poll rebuilds a connection pool and pays a fresh TCP
   connect every iteration, which is exactly the cost that blows the
   deadline. `services/star-adventurer-gti/tests/bdd/world.rs`
   (`wait_for_command_log`) and
   `services/gemini-powerbox-adv3-driver/tests/bdd/world.rs`
   (`http_client`) are the reference shapes.

   Size the deadline against the *poll loop*, not against any call it
   bounds. The deadline is a `tokio` timer, so it fires on schedule while
   the shared loop ([§5.7](#57-never-block-in-a-step--the-whole-suite-shares-one-poll-loop))
   is not polling the request at all — a request the service answered
   promptly then comes back as "operation timed out", and a starved client
   is indistinguishable from a dead server. On the sanitizer leg that loop
   has been measured unpolled for ~10 s at a stretch (planetarium-bridge:
   10 s between the harness parsing the bound-port line and the very next
   statement taking `Instant::now()`), so a 10 s deadline there burns a
   30 s budget in three spurious timeouts. Clear the worst
   observed stretch by a comfortable multiple, and keep the deadline a
   small fraction of the budget so a wait still gets several real attempts.
3. **Make the budget a wall clock, not a poll count.** `for _ in 0..240 {
   … sleep(25ms) }` reads like a 6-second wall and is not one: each
   iteration also pays a full round trip, so the real budget is
   `240 × (25 ms + RTT)` — it *stretches* on a loaded runner, which
   sounds forgiving but means the number in the panic message is a lie
   and the real budget is unknowable from the source. Worse, the same
   shape used against work whose cost scales with the request gives
   every case the same nap count regardless: a poll-count
   `wait_image_ready` in the three camera suites would allow a
   6.5-megapixel frame exactly what it allows a 64×64 one. Take
   `Instant::now()` before the loop and
   compare `start.elapsed()` against a named budget each pass, then
   report *that measurement* in the panic alongside the budget — when
   the budget turns out to be the thing that was wrong, the elapsed
   time is the number you need, and reconstructing it from surrounding
   CI timestamps is guesswork. Size the budget for the slowest runner
   in the fleet, not the box you are typing on — CI's
   floor is a 3-core macOS runner carrying several BDD suites at once
   (`--local_test_jobs=HOST_CPUS*1.25`), where a wait that finishes in
   about a second locally has been measured at 7.5 s.
   `IMAGE_READY_BUDGET` in
   `services/{zwo,qhy,svbony}-camera/tests/bdd/world.rs` is the
   reference shape.

   For a suite that spawns a service per scenario the real floor is
   lower still, and it is not a Bazel leg at all: `safety.yml`'s nightly
   `ubuntu / nightly / address` runs the whole workspace's tests against
   ASan-instrumented binaries, so a 69-scenario suite puts ~68
   instrumented services through startup at once on a 4-vCPU runner.
   Measured on planetarium-bridge, spawn to device-registered: 0.8 s for
   one uncontended instance, a 27 s median for the herd, and 46 s median
   with a 74 s tail on a noisy runner — against 15 s for the same herd on
   the leak leg. Size against that leg, or the budget that looks generous
   next to a coverage run is under the sanitizer leg's *median*.

   Then check that budget against the target's own timeout: a per-wait
   deadline is only a diagnostic if the suite survives long enough to
   print it. A `rust_test` with `size = "small"` gets 60 s for *all* the
   scenarios it runs, so one scenario spending a 20 s budget can push
   the shard into an opaque Bazel `TIMEOUT` that names nothing. Size the
   target so the deadline fires first (the camera `bdd` targets are
   `size = "medium"` for this reason), and put the reasoning in a
   comment on the attribute — `services/rp/BUILD.bazel` and
   `services/session-runner/BUILD.bazel` are the precedent.
4. **A budget bounds a hang; it is not a timing assertion.** Sizing one
   as a small multiple of how long the wait *should* take reads like a
   contract and enforces nothing: no assertion fires when the wait comes
   in under it, so the only thing that number decides is how long the
   suite waits before reporting a hang. What it does buy is a
   per-scenario constant nobody can justify a month later, and the
   tightest of them going red first on the slowest leg.
   With planetarium-bridge's three slew waits at 10 s, 3 s and 5 s over
   simulated slews of 1 s, 1 s and 2 s, the 3× one fails on the
   coverage leg while its 10× sibling — same 1 s slew, same poll, same
   run — does not. Prefer one named budget per suite (that suite's
   `WAIT_BUDGET`), generous enough that the slowest leg never reaches it,
   with the target's own `size` as the outer bound. A generous budget
   cannot weaken an assertion it does not make; it only makes a genuine
   hang slower to report, and cucumber
   runs scenarios concurrently, so that cost is paid once by the suite
   rather than once per scenario. When a scenario really does need to pin
   how long something takes, assert *that*, and put the number in the
   feature file where
   [§2.5](#25-make-contract-constants-explicit-in-steps) can see it.

   One caveat that rule 2 already implies and this rule depends on: a
   wall-clock budget bounds a wait only if every call inside it can
   return. A client with no request deadline parks the whole wait inside
   one `await`, the elapsed check never runs, and the hang surfaces as
   the opaque target timeout the budget existed to prevent. Give the
   shared client a timeout, and the stalled call then lands in the
   wait's own last-error slot, which is where you want to read it.

#### 5.10 Assert the effect, not the timing, when a failure mode is "the OS killed it"

A process that is hard-killed dies *faster* than one that shuts down
gracefully. Any test that infers "we stopped it cleanly" from how long
the stop took therefore passes most loudly in exactly the case it was
meant to catch.

That is not hypothetical: `bdd-infra` stops services with the platform's
graceful signal, `CTRL_BREAK_EVENT` on Windows, and a runner that handles
only Ctrl+C leaves that event unregistered. Windows' default handler then
terminates every service — promptly, with a normal-looking exit and no
error anywhere — and the timing guard
(`test_stop_completes_via_graceful_signal`) stays green. The only visible
trace is an *absence*: in one measurement the runner's shutdown log line
appeared 67 times in a local Linux run of one suite and 0 times across a
27k-line Windows CI job.

So when the thing under test is a shutdown, a cleanup, a flush, or a
teardown, assert on something the path itself produces — a marker file
the child writes from inside its stop handler, a persisted record, a
final log line — and prefer a fixture that goes through the **real**
production entry point. `bdd-infra`'s `test_service --graceful-probe`
runs `ServiceRunner` itself for that reason: a hand-rolled
`tokio::signal` await in the fixture would have kept passing no matter
which events the runner registered.

The same rule catches a subtler shape: a wall-clock *ceiling* standing in
for an outcome the wire already reports. plate-solver's supervision
escalates from a graceful signal to a force-kill after a 2 s grace. With
a 100 ms timeout, a ceiling of 2500 ms on the graceful path's response sits
400 ms *above* the force-kill path's own ~2100 ms floor, so it separates
neither outcome from the other — while a contended Windows runner can push
a ~100 ms request to 3.8 s and fail the leg. Two questions retire that
whole class:

- *Does the ceiling sit between the outcomes it claims to tell apart?*
  If it sits above both, it asserts nothing and only measures load. Check
  the arithmetic against the production constant, not against how long
  the happy path takes locally.
- *Is the outcome already observable?* It usually is, and reading it
  beats timing it. Here both outcomes share the frozen `solve_timeout`
  error code, but the envelope's `message` says `(terminated)` or
  `(killed)` — so the scenarios assert that instead, which is both
  load-proof and strictly stronger than any ceiling.

Note the asymmetry with a *floor*, which stays sound: contention can only
make a request take longer, so a floor of timeout plus grace (`at least
7000 milliseconds` against the scenario's 5 s timeout) still proves the
grace period elapsed. Do not add a ceiling beside it for symmetry. And a
ceiling is not the hang bound people assume it is — it is evaluated
only once the response has arrived, which is precisely the case where
nothing hung. What bounds a hang is a timeout on the shared client
(§5.9 r2), sized above the slowest response the service can legitimately
produce.

Corollary for cross-platform gaps: resist `#[cfg(unix)]` on a test whose
contract is cross-platform. Gating is right when the *fixture* needs a
Unix mechanism (see the `--epipe-probe` tests, which need a SIGTERM
handler to keep writing during shutdown); it is wrong when it merely
makes the suite green on the platform where the behaviour is broken.

#### 5.11 A step that starts work in the background needs a barrier before the next state change

A step that spawns a task and returns has started nothing the service
can see yet. The task still has to connect, handshake, and dispatch its
request, and the scenario's next step runs concurrently with all three.
When that next step changes the state the background work is supposed
to meet, the scenario is a coin flip between two code paths — and both
of them are correct, so the losing side fails on a message from a
mechanism the scenario never meant to exercise.

rp's `spawn_background_call` is the reference case. It drives a second
MCP session so a scenario can put a gated tool in flight and then flip
the safety monitor to unsafe. rp's contract says a call racing that
transition is *either* refused at the gate *or* cancelled in flight,
never run — so the scenario has to pin down which one it is asserting.
The helper connects the second session in the step (a `server/discover`
round trip does not belong in the race), but the tool call's own POST
is still outstanding when the step returns, and rp publishes no
"registered" signal, so the feature file supplies the barrier:

```gherkin
When a second MCP client starts a slew to ra "10.6847" dec "41.2689" in the background
And the test webhook receiver has received a "slew_started" event
And the safety monitor reports unsafe
Then the background "slew" call should fail with "cancelled: safety" within 2 seconds
```

Rules for that barrier:

1. **Wait on something the service produced**, not on the client. The
   background task knowing it sent a request proves nothing about
   arrival. An event the service emits from inside the work
   (`*_started`), a stub recording the call it served (`the tool
   provider has received a call to …`), or a state read that only the
   started work can satisfy — all fine. A sleep is not.
2. **Put it in the feature file, not the helper.** "The slew was in
   flight" is a precondition of what the scenario claims, and per
   [§2.5](#25-make-contract-constants-explicit-in-steps) a reader
   should learn that from `tests/features/` alone. Burying it in the
   spawn helper makes every scenario read as if the ordering were
   incidental.
3. **Pick a barrier that is strictly downstream of the mechanism under
   test.** `slew_started` is emitted by the slew body, which runs after
   the call is registered — so it proves registration too. A barrier
   upstream of the state the assertion depends on narrows the race
   without closing it.

#### 5.12 A stub the code under test dials *by name* must own the port in both address families

IPv4 and IPv6 are separate port spaces. A stub bound to `127.0.0.1:0`
leaves `[::1]:<port>` free, and any other process in the run can take it
— concurrently, with no error on either side. `localhost` resolves to
`::1` first on every host the suites run on, so whatever holds the IPv6
half is what a client dialling `localhost:<port>` reaches. The stub is
never consulted, no fallback happens (the connect *succeeded*), and the
scenario asserts against a stranger's answer: a non-HTTP one surfaces as
a transport error, an HTTP one as the wrong status.

With an IPv4-only stub, the scenario in doctor's aggregation suite that
stages a management endpoint answering unparseable JSON gets
`invalid HTTP version parsed` instead — bytes that are not HTTP at all,
from a listener the suite never started.

The rule has two halves:

1. **Bind both loopback addresses when the client dials a name.** Draw an
   ephemeral port on `127.0.0.1:0`, then bind `[::1]` at that same port
   and serve both listeners from one router. On `AddrInUse` for the
   second bind, hold the first listener and draw another port — freeing
   it invites the kernel to hand the same one back.
   `services/doctor/tests/bdd/loopback.rs` is the reference.

   **Settle "this host has no IPv6" with its own bind, not with the
   paired bind's error.** A host without the family is a real case and
   needs an IPv4-only stub, since nothing can squat `[::1]` there
   either. Bind `[::1]:0` once up front to answer that, at a port
   nobody is contending for. A catch-all arm on the *paired* bind
   instead — anything that is not `AddrInUse` means no IPv6 — reopens
   the gap silently on a host that has IPv6 and merely hit a resource
   or permission error.

   Tolerate exactly `AddrNotAvailable` from that probe and fail the
   setup on anything else, the rule `rusty-photon-tls`'s own
   `bind_dual_stack_ipv6` test already applies. Know what it trades: a
   kernel built without `AF_INET6` fails the `socket` call with
   `EAFNOSUPPORT`, and stable Rust reports that as the unmatchable
   `Uncategorized`, so such a host panics rather than taking the
   IPv4-only path it could have used. Loud on an exotic host beats
   silently half-owning a port on a normal one.
2. **Do not bind all interfaces to get there.** Go's `":<port>"` and
   .NET's `"*"` are dual-stack wildcard binds: they solve the stub's own
   problem while creating exactly this hazard for every sibling suite,
   on a port nobody chose. Spell the loopback host out.

`rusty_photon_tls::server::bind_dual_stack` is **not** the fix, despite
the name. It widens only the unspecified address, and to every interface,
which half 2 rules out; handed `127.0.0.1` it returns a plain IPv4
socket, because the socket domain comes from the address. Swapping it in
changes nothing.

A client that dials a bound `SocketAddr` rather than a name is not
exposed — there is only one address to reach, and it is the stub's. The
hot-reload server in doctor's `tls_renew_steps.rs` binds `127.0.0.1`
alone for that reason, and `pebble.rs` dials Pebble at `127.0.0.1` with a
comment saying so. The mirror case, where the *service under test* owns one
family and the test's client dials it, is
[§5.15](#515-a-test-dials-the-service-under-test-at-the-address-it-bound-not-localhost).

This is one variant of a family. The *dead-port* shape (§5.1) binds `:0`,
reads the port, drops the listener, and races a foreign server into the
freed port. Here the listener is never released; what is unguarded is the
other address family.

A third variant needs no stub: a harness that hands a child it spawns a
port drawn the dead-port way. Another process's server of the same kind
can take the port first, and a readiness probe that asks only "is
something healthy there?" adopts it before the child fails its bind and
exits. An OmniSim harness built that way can run two `rp:bdd` shards
against one simulator, one shard's per-scenario resets moving the other's
filter wheel in the middle of its scenario. The cure is the
pattern every service binary here already follows: the child binds port
0 and prints the port it got, and the harness reads it back —
`bound_addr=` for our services, Kestrel's `Now listening on:` line for
OmniSim, geckodriver's `Listening on` line for the browser harness
(`bdd_infra::parse_port_after`), and for `WebKitWebDriver`, which prints
none, the port its process listens on, read from `/proc`. A child that
cannot report its port, like Pebble and its sidecar, or `safaridriver`, is
told one, and then its readiness check must prove that what answers is
that child (§5.1, §5.6, §10.4).

---

#### 5.13 A sweep against OmniSim pins its star threshold — the simulator's frames are not starless

Every focus sweep in the BDD suites is meant to fail `not_enough_stars`:
the fit, the gate, the confirmation and the shift are pinned by unit
tests over synthetic frames, and the scenarios pin what the *failure*
path exercises (the grid walk, the retry, the put-back, the record, the
events). That rests on the frames carrying no detectable stars — which
is **not** a property OmniSim has. It renders the `m42-800x600.jpg` star
field it ships, so the only question is whether rp's detector sees the
stars, and at the exposures the suites use that is a coin flip:

- OmniSim scales the rendered image by `lastExposureDuration`, the
  **wall-clock** time it measured for the exposure
  (`DateTime.Now - exposureStartTime`), not by the duration the caller
  asked for, and rounds the product to whole ADU.
- At the 100 ms the sweeps request, the brightest star cores land within
  about one ADU of the detector's default threshold
  (`sigma_clipped_mean + 5σ`), and the rounding decides it. Measured
  against the pinned OmniSim release, the detected count swings between
  0 and 8 across neighbouring requested durations (100 ms, 130 ms,
  140 ms, 200 ms, 220 ms …) — and between two frames at the *same*
  requested duration, because the measured one differs by a few
  milliseconds.
- So a runner that overshoots the request by a few milliseconds hands
  the sweep stars, a fit and a *successful* `focus_train`. A 3-core
  macOS CI runner carrying several BDD suites at once does exactly that:
  with the threshold left at its default, `//services/focus-model:bdd`
  fails two or three of its `should return an error` steps per run on
  `bazel / macos-latest`, a different set each time, while Linux and
  Windows stay green.

**The rule.** A capture sweep that wants starless frames says so, with
`threshold_sigma` pinned to `bdd_infra::rp_harness::STARLESS_THRESHOLD_SIGMA`
— a threshold no frame can clear, so the premise holds on every platform
and at any timing. Pin it where the sweep's parameters are set,
focus-model's per-train block
(`bdd_infra::rp_harness::starless_focus_train()` builds one, and
session-runner's deep-sky scenarios register the provider with it).
Never leave it to the default and hope.

One limit is worth knowing. A scenario that wants the detector's real
behaviour wants a fixture, not the simulator: `measure_basic` / `detect_stars` / `compute_snr` assert only
"a non-negative count" against a simulator frame for this same reason,
and the star-level assertions live in unit tests over synthetic frames.

#### 5.14 Never assert a mount read-back against the RA you synced

`SyncToCoordinates` does **not** land OmniSim's telescope exactly on the
RA you asked for, and the size of the miss is a wall-clock artefact of
the runner. A scenario that syncs to an RA and then asserts the mount
reports that same RA back is asserting on how fast the machine is.

The mechanism, measured against the fork's `v0.5.0-467.2` release (the
pinned `467.5` changes only `DestinationSideOfPier` in its telescope
code):

- `MountFunctions.ConvertRaDecToAxes` builds the mount axis from the
  **cached** `TelescopeHardware.SiderealTime`, which is refreshed only
  by `UpdatePositions()` at the tail of each `MoveAxes()` tick
  (`TIMER_INTERVAL` = 100 ms).
- `SyncToTarget()` writes the axis from that cached value and then calls
  `UpdatePositions()`, which refreshes the sidereal time and re-derives
  the reported RA from the axis it just wrote. The reported RA is
  therefore `requested RA + (however stale the cache was)`.
- Normally the next tick cancels it: the tick's `dt` runs from
  `lastUpdateTime`, which is the same tick that took the stale snapshot,
  so the tracking back-fill absorbs the difference exactly.
- But `TelescopeHardware.Start()` — run on every
  `PUT /simulator/v1/telescope/0/restart`, i.e. on **every scenario**
  via the §5.5 reset hook — sets `lastUpdateTime` without refreshing the
  sidereal-time cache. The back-fill window is truncated and the offset
  becomes permanent. Tracking then *holds* the mount at the offset
  position, so this is a fixed error, not a drift.

Two different numbers matter here, and they are easy to conflate.

*How far the sync lands from the RA you asked for* is the wall-clock
quantity, and it is not small: measured with bare Alpaca calls, a sync
issued right after a restart keeps +0.0002…+0.0003° for the rest of the
scenario; a real `rp:bdd` run on an idle container landed +0.0012° out;
and with the simulator process stalled for 3 s across the restart, one
trial in six kept **+0.0128°** — 46 arcsec, enough to fail a
`//services/rp:bdd` scenario that asserts against the synced literal on
`bazel / windows-latest`.
There is no bound to quote: the offset is however long the simulator's
timer was stalled. The same effect at its ordinary magnitude — one timer
interval — is what `SLEW_ECHO_TOLERANCE` in rp's `mount_steps.rs` absorbs; it
is a stale clock, not float drift in a coordinate transform.

*How far two reads of the same tracking mount disagree* is the other
number, and it is tiny: ~2e-6°, the simulator's per-tick numerical
noise. Tracking holds the mount at whatever position the sync landed on,
so the offset above is a constant the reads share and cancel.

**The rule.** Assert a forwarded pointing value against what the mount
*reported*, not against the literal the scenario synced to. Read the
position back (`get_mount_position`) next to the call under test and
compare the two reads: they share the sync offset, so the budget is only
the ~2e-6° noise above and nothing is charged for how long the runner
took. Keep a separate, coarse bound against the synced literal when the
scenario wants to know the mount is still pointing where it was put.
Better still, when `rp` records what the mount reported, compare against
the record: `plate_solve.feature`'s "A frame's recorded pointing is the
position hint" checks the forwarded hint against the frame's sidecar
`pointing`, so the ×15 hours-to-degrees guard needs no tolerance at all.

Widening the tolerance instead is the wrong fix twice over: it is
unbounded (the offset is however long the runner stalled), and the tight
bound is what catches the unit-conversion defect the assertion exists
for.

#### 5.15 A test dials the service under test at the address it bound, not `localhost`

This is [§5.12](#512-a-stub-the-code-under-test-dials-by-name-must-own-the-port-in-both-address-families)
seen from the other side. A service a suite spawns on `127.0.0.1` binds
one address family. A client that dials it as `localhost:<port>` gets
`::1` first from the resolver on every host the suites run on, and the
connect lands on whatever holds `[::1]:<port>`. Under `bazel test` and
`bazel coverage` that is any other suite's listener, running beside this
one with no sandbox between them. The connect succeeds, so nothing falls
back to IPv4. The stranger answers every poll for as long as it holds the
port, and the readiness probe gives up while the service it waited for
sits healthy and idle: a suite dialling `localhost` this way records 60
fast failures against a service that has logged its bind. A service
under test binds `127.0.0.1`
([§5.17](#517-a-service-under-test-binds-127001)), so dialling the
address it bound is dialling `127.0.0.1`.

The rule:

1. **Dial `127.0.0.1`, over HTTP and HTTPS alike.**
   `ServiceHandle::base_url()` already does this for HTTP (for a service
   bound to every interface it dials `[::1]`, §5.17 rule 3); spell HTTPS the
   same way, `https://127.0.0.1:<port>`. The certificates `PkiFixture`
   mints (through `rusty_photon_tls::test_cert`) carry `127.0.0.1` and
   `::1` as IP SANs beside `localhost`, so the handshake validates against
   the address. The shared steps (`tls_auth_smoke_steps!`,
   `setup_pages::adopt_tls_auth`) dial it this way.
2. **The same goes for a URL a test hands a service to call.**
   session-runner's `mcp_server_url`, a sentinel monitor's `host`, the
   probe URL a unit test passes to the code under test: the service's own
   client dials these, and nothing done to the test's client reaches them.
3. **A test whose subject is name validation keeps the name and pins it.**
   Where checking the certificate against its `localhost` SAN is the
   point, as in `rusty-photon-tls`'s `tls_roundtrip.rs`, build the client
   with reqwest's `ClientBuilder::resolve("localhost", 127.0.0.1:0)`. The
   request keeps the name for the handshake and connects to the address
   the server bound; the port in the override is ignored in favour of the
   URL's. This only works for a client the test builds itself.
4. **A longer wait is not a fix.** The stranger answers for as long as it
   holds the port, so more polls only fail more slowly.

When `wait_until_ready` gives up it says what answered: the scheme it
dialled, the attempts and the time they took, and the last outcome. A
status comes with the peer address that sent it (`404 Not Found from
[::1]:36447` names a stranger outright), and a transport error with its
causes (`invalid HTTP version parsed` is a stranger that does not speak
HTTP, `Connection refused` is nobody there at all).

Doctor's suite is the exception: doctor's own probe dials its stubs by
name on purpose, so those stubs own both families (§5.12), and the steps
that check them over HTTPS dial `localhost` too.

#### 5.16 A step that reads a file the service writes in the background waits for the service's word that it is written

A service that writes a record from a thread or task of its own can
answer the request that changed it before the file holds the change: the
request waits for the write only up to a bound, and a loaded host's disk
can take longer. A step that reads the file once, straight after the
request, then reads the record as it was before.

Polling the file until it holds the expected value trades that false
failure for a vacuous pass. Where the expected value is one the file
already held (a refusal that must leave the record as it was, a reload
that must keep it, a value an earlier step wrote), the first read
accepts the old file, and a wrong change still waiting for the writer
never gets read.

1. **Wait for the service to say the file holds what its memory holds,
   then read the file once.** ap-mount's mock binary serves
   `GET /debug/v1/mock-state-record`, `{"written": bool}`, answered at
   once without waiting. `ApMountWorld::read_state_record` polls it as
   [§5.9](#59-steps-that-poll-a-service-over-http-must-tolerate-a-failed-fetch)
   says before it reads. Every change the earlier steps made to memory
   is then in the file.
2. **Polling for the value is enough only when no earlier record holds
   it**, as in a transition where every intermediate state differs
   from the expected one.
3. **Prove it with a writer delayed past the service's own bound.** The
   read-once step fails. The barrier passes. A product mutation that
   leaves the wrong value in memory still fails, which shows the barrier
   is not vacuous.

#### 5.17 A service under test binds `127.0.0.1`

Every service a suite spawns binds `127.0.0.1`: its test config's
`server` block names `"bind_address": "127.0.0.1"` beside `"port": 0`.
Left at the default, `0.0.0.0`, the service binds every interface
through one IPv6 socket
([workspace.md § Listening sockets](../workspace.md#listening-sockets)),
and on macOS that socket's port can be one another process already
listens on at `127.0.0.1`.

XNU picks the port of a port-0 bind among sockets of the bind's own
family. Its IPv6 search (`in6_pcbsetport`, through
`in6_pcblookup_local`) skips every socket without `INP_IPV6`, so it
cannot see an IPv4 listener on `127.0.0.1` — an OmniSim
(`--urls=http://127.0.0.1:0`), a `bdd-infra` stub — and can hand the
service that listener's port. A connection to `127.0.0.1:<port>` goes to
the listener bound to exactly that address before any wildcard one
(`in_pcblookup_hash`), so the sibling answers every request the test
makes, the readiness probe included: OmniSim serves the same Alpaca
management endpoints, and is adopted as the service. Linux refuses a
dual-stack bind beside an IPv4 listener on its port, and Windows refuses
it under `SO_EXCLUSIVEADDRUSE`, so only macOS sees this. The macOS CI
leg runs every suite at once (the `bdd-sharded` action), and there it
shows as a scenario answered by a stranger, a different scenario on each
run: a dewpoint the driver's mock never serves, OmniSim's camera's
UniqueID, .NET's "The given key 'pressure' was not present in the
dictionary".

An IPv4 bind's port-0 search counts every IPv4 socket on a candidate
port, whatever its address, and every dual-stack one. A service on
`127.0.0.1` therefore cannot be handed a port a sibling holds.

The rule:

1. **Bind the service under test to `127.0.0.1`.** A JSON config spells
   it in the `server` block. A config built from the service's own
   `Config` sets `server.bind_address` before it is serialised: the
   serialised default names `0.0.0.0` whether or not the test chose it.
   `PkiFixture::server_block` and the `rp_harness` configs bind it
   already.
2. **`ServiceHandle` refuses a service that bound every interface.** It
   reads the address the service announces after `bound_addr=`, stops a
   service bound to the unspecified address, and panics naming this
   section, from `try_start*` too: a refusal is a fault in the test's
   setup, and an error would read, to a step that falls back on a failed
   start, as a service that would not start. A suite that misses rule 1
   fails on its first scenario on every platform, not now and then on
   macOS.
3. **A scenario about binding every interface says so.** One whose
   subject is that bind, such as the MCP host allowlist's, starts its
   service with `ServiceHandle::start_on_every_interface`, or sets
   `TlsAuthState::every_interface` for `tls_auth::spawn_service_handle`.
   Its one dual-stack socket answers at `[::1]`, which
   `ServiceHandle::base_url` and `TlsAuthState::loopback` dial for an IPv6
   bind, and an IPv4 listener sharing its port on `127.0.0.1` cannot
   answer there. A sibling listening on `[::1]` itself, such as doctor's
   name-dialled stubs (§5.12), still can, so such scenarios stay few.

---

### 6. Unit Test Rules

These rules apply to traditional `#[test]` and `#[tokio::test]` tests.

#### 6.1 One Test Function Per Behavior

Each test should verify exactly one behavior. Name the test `test_<component>_<behavior>`:

```rust
#[tokio::test]
async fn test_focuser_position_not_connected() { ... }

#[tokio::test]
async fn test_focuser_move_negative_position_rejected() { ... }
```

#### 6.2 Use `unwrap()` Over `assert!(result.is_ok())`

Per AGENTS.md Rule 7: prefer tests that fail with clear errors. `unwrap()` produces a message showing **what** the error was. `assert!(result.is_ok())` just says `false`.

**Good:**
```rust
let position = device.position().await.unwrap();
assert_eq!(position, 10000);
```

**Bad:**
```rust
let result = device.position().await;
assert!(result.is_ok());
```

#### 6.3 Test Both Success and Error Paths

For any operation that can fail, write separate tests for the success path and each meaningful failure mode. Assert the specific error code, not just that an error occurred.

```rust
#[tokio::test]
async fn test_focuser_position_connected() {
    // ... connect ...
    let position = device.position().await.unwrap();
    assert_eq!(position, 10000);
}

#[tokio::test]
async fn test_focuser_position_not_connected() {
    let err = device.position().await.unwrap_err();
    assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
}
```

#### 6.4 Test File Organization

- `src/<module>.rs` `#[cfg(test)] mod tests` -- Unit and mock-based component tests (inline with source)
- `test_integration.rs` / `test_lib.rs` -- Server, run-loop, and CLI integration tests. Aim to keep these in one binary per service when practical so cargo links fewer integration targets; some services split by concern where the categories share no helpers.
- `conformu_integration.rs` -- ASCOM conformance (self-skips without `CONFORMU_PATH`; see §1.4)

#### 6.5 Mock Infrastructure Lives in Test Files

Hand-written test doubles (ppba-driver's `FailingPpbaTransportFactory`, upbv2-driver's `PpbaPingFactory`) are defined in the `#[cfg(test)]` modules that use them. They are NOT feature-gated. A double the unit tests of several drivers share lives in the `transport-doubles` crate, a dev-dependency: `HoldingFactory` (§6.14), and `FailingFactory`, which fails the next frame sent so a test reaches a driver's wire-failure branches, and every open while the test says, so a reconnect stays in progress. The `mock` feature is reserved for the device simulators in `src/mock.rs` (`MockPpbaTransportFactory`, `MockQhyTransportFactory`), which stand in for the serial port in ConformU, server and BDD tests.

#### 6.6 Serialize Tests That Share Process-Global State

Tests that touch process-global state cannot run concurrently in the same
process. Guard each one with a shared static `Mutex<()>` held for the whole
test body. Two cases occur in this repo, below. A server test is not one of
them: it binds port 0, builds its own mock, and leaves Alpaca discovery off
(`discovery_port: None`, the default), so it shares nothing with another,
and a ConformU run spawns its own driver on its own port.

**mockall static-function / `#[automock]`-on-a-module mocks** (e.g. the FFI
mocks in `qhyccd-rs`, where `OpenQHYCCD_context()` and friends are generated
from `#[cfg_attr(test, automock)] mod libqhyccd_sys`). mockall stores every
`*_context()` expectation in **process-global** state, so two such tests
running on different threads in one process corrupt each other's
expectations — surfacing as `fragile` "destructor ran on wrong thread"
panics and `called 0 time(s) which is fewer than expected 1` failures that
abort the test binary (SIGABRT). Every such test must hold a shared guard as
its first line:

```rust
static MOCK_FFI_MTX: std::sync::Mutex<()> = std::sync::Mutex::new(());

// Tolerate poisoning: these tests `assert!`/panic on failure, which would
// otherwise poison the mutex and cascade into spurious later-test failures.
fn mock_guard() -> std::sync::MutexGuard<'static, ()> {
    MOCK_FFI_MTX.lock().unwrap_or_else(|p| p.into_inner())
}

#[test]
fn open_succeeds() {
    let _mock = mock_guard(); // FIRST line, before any *_context() call
    // ... program OpenQHYCCD_context() etc. ...
}
```

`cargo nextest` (the project's standard Cargo test runner)
isolates each test in its own process and hides this — but plain
`cargo test` runs them as threads. That includes the nightly **safety**
sanitizer workflow and a developer running `cargo test -p qhyccd-rs`, both
of which abort without the guard.

**Tests that start child processes, when any of them writes an executable
and runs it.** The process's descriptor table is the shared state. A test
writes a stand-in script, and while the script is still open for writing,
another test forks a child. The child inherits the write descriptor and
keeps it until its own exec closes it (`O_CLOEXEC`). The first test's exec
of the script inside that window fails with `ETXTBSY` ("Text file busy").
Any test that starts a child can be the one that forks, so **every** test in
the binary that starts a child takes the lock, not only the ones that write
a script. A test whose child is started by the code under test holds the
lock across that call. Doctor's unit tests take
`test_support::fork_lock().await` (`blocking_fork_lock()` in a synchronous
test), and bdd-infra's stand-in ConformU tests take `ONE_AT_A_TIME`. Do not
retry the spawn on `ETXTBSY`: that tolerates the race instead of removing
it. Windows has no `ETXTBSY`, so the race is a Unix one. `cargo nextest`
hides this race too, but Bazel's `rust_test` runs a binary's tests as
threads, as plain `cargo test` does.

#### 6.7 Mock Strategy: Hand-Written vs mockall vs axum stub

The project uses three mock strategies. The full rationale and the
empirical comparison that produced this rule live in
[ADR-004 — Testing Strategy for HTTP-Client Error Paths](../decisions/004-testing-strategy-for-http-client-error-paths.md).
The summary follows.

**Hand-written mocks** — Use for stateful device simulators that maintain internal
state across multiple calls. These mocks simulate hardware behavior: they process
commands, maintain device state (temperature, position, voltage), and return
responses from a queue. mockall cannot express this kind of stateful simulation.

Examples: `MockPpbaTransportFactory` and `MockQhyTransportFactory` in
ppba-driver's and qhy-focuser's `src/mock.rs`, which simulate serial port
communication with response queues and device state machines.

**mockall (`#[automock]`)** — Use for service-boundary traits where you need simple
"expect this call, return this value" behavior. These are thin abstractions over
external APIs (HTTP clients, DNS providers, ACME protocol) where the mock just
needs to return canned responses or verify call arguments. **This is the default
for HTTP-client error-path tests**.

Examples: `HttpClient` trait in sentinel (mocks reqwest for `AlpacaSafetyMonitor`
and `PushoverNotifier`), `DnsProvider` trait in doctor's provisioning module
(mocks Cloudflare API), `AcmeClient` trait in the same module (mocks Let's
Encrypt ACME protocol).

**In-test axum stub server** — Use as the **escape hatch** when the production
code traverses a wide foreign trait surface that mockall would generate huge
boilerplate for. The qualitative threshold is roughly 10 methods on the trait
you'd need to mock: at the small end (3-method `HttpClient`), mockall is clean;
at the large end (76-method `ascom_alpaca::Camera`), it is not.

Spawn an axum server on `127.0.0.1:0` inside the test, configure routes that
return canned wire-format responses, point the production code at the bound
address. rp's `spawn_stub` (`services/rp/src/equipment/test_support.rs`)
does the spawning; a wire-format body or an assertion that repeats across
tests becomes a helper of its own, so per-test bodies stay short.

Examples: the `connect_camera_*` tests in `services/rp/src/equipment/camera.rs`
(failure-branch tests against the ascom-alpaca client);
`services/sky-survey-camera/tests/bdd/world.rs` (stateful behaviour switching
for survey responses).

**How to use mockall with async traits:**

Place `#[automock]` before `#[async_trait]` on the trait definition, gated to
test builds only:

```rust
#[cfg_attr(test, mockall::automock)]
#[async_trait]
pub trait MyService: Send + Sync {
    async fn do_something(&self, input: String) -> Result<String>;
}
```

In tests, configure expectations on the generated `MockMyService`:

```rust
let mut mock = MockMyService::new();
mock.expect_do_something()
    .withf(|input| input == "expected")
    .returning(|_| Ok("result".to_string()));
```

**Decision rule for HTTP-client error paths:**

```
Stateful device simulator (multi-call state, command processing)?
└── Hand-written mock.

Otherwise: dependency surface ≤ ~10 methods?
├── Yes  → mockall + thin trait. Wrap only the methods used; gate
│         #[cfg_attr(test, mockall::automock)] on it; inject via Arc<dyn _>.
└── No   → axum stub server. Spawn axum on 127.0.0.1:0; extract helpers
          for repeated wire format; assert on the production-side outcome.
```

`httpmock` is not used, for the failure modes the comparison linked above
measured: a silently omitted `Content-Type`, a behaviour-switching
regression, and forced async propagation.

#### 6.8 Do Not Assert on Captured Tracing Events

**Never assert that a `warn!` / `info!` / `debug!` fired by installing a
thread-local subscriber (`tracing::subscriber::set_default` /
`with_default`) and counting captured events.** It is unsound in a parallel
test binary, and unlike §6.6 a mutex cannot fix it.

`tracing` caches each callsite's `Interest` in a **process-global** slot.
The first thread to reach a given `warn!` registers it, and — when one or
zero dispatchers are registered, the normal state in a test binary —
registration resolves the interest from *that thread's* default subscriber
(`tracing-core`'s `Rebuilder::JustOne` → `dispatcher::get_default`). If the
registering thread has no subscriber, `NoSubscriber::register_callsite`
returns `Interest::never()`, which is then stored **globally**. Every later
`warn!` at that callsite short-circuits on the cached `never` *before any
dispatcher is consulted* — including on a thread that does hold a live
`set_default` guard. The cache is only repaired by the next `Dispatch::new`.

So a test asserting "exactly one warn" fails with `left: 0` whenever some
*other* test in the same binary happens to touch the same callsite first
while carrying no subscriber. The failure is undercount-only,
platform-independent, load-sensitive, and hits just one of the asserting
tests per run. The deterministic reproduction is:

```rust
fn emit() { tracing::warn!("shared callsite"); }

let counter = /* a WARN-counting Layer */;
let _guard = tracing::subscriber::set_default(registry().with(counter.clone()));
std::thread::spawn(emit).join().unwrap();  // registers the callsite as `never`
emit();                                     // silenced, despite the guard
assert_eq!(counter.count(), 1);             // fails: left: 0
```

**Do this instead: assert the state machine, not the log.** Extract the
decision the log hangs off into a pure function, test it exhaustively, and
assert the observable state it drives. The log becomes an unasserted side
effect.

```rust
const fn is_limit_detect_rising_edge(previous: Option<bool>, current: bool) -> bool {
    match previous { None => current, Some(prev) => !prev && current }
}

if is_limit_detect_rising_edge(*last, status.limit_detect) {
    warn!("Falcon reported limit_detect after move toward {target:?}");
}
```

See `services/pa-falcon-rotator/src/manager.rs` (`edge_rule_tests` for the
rule, `read_status_records_each_limit_detect_observation` for the wiring).

Installing a process-global floor subscriber once per binary also suppresses
the flake, and is **not** the fix: it narrows the window rather than closing
it (`set_global_default` publishes `GLOBAL_INIT = INITIALIZED` only *after*
`Dispatch::new`'s interest rebuild, so a callsite first touched inside that
gap still caches `never`), it burns the binary's single `set_global_default`,
and leaving it in place would read as an endorsement of the capture pattern.

The same `enabled` gate has a second consequence that is not about
assertions at all — a computed field value never runs under test. See
§6.11.

#### 6.9 Testing a Negative: Watch a Window, Do Not Sample After a Nap

When the property under test is that something **does not happen** — a
decision *not* to act — there is no completion signal to wait on, because
nothing is produced. The tempting shape is to wait for the nearest related
signal, sleep a little to let the code under test run, and then assert once:

```rust
// WRONG: the nap is load-bearing for the test's ability to FAIL.
wait_for(some_related_signal).await;
tokio::time::sleep(Duration::from_millis(50)).await;
assert_eq!(device.camera_state().await.unwrap(), CameraState::Exposing);
```

The failure mode is asymmetric and therefore invisible. If the code under
test has not run yet when the sample is taken — a loaded runner, a slow
scheduler hop off the blocking pool — the assertion passes **whether or not
the bug is present**. A too-short nap never produces a failure; it produces a
green test that has silently stopped testing anything. Green stays green, so
nothing tells you the coverage is gone. And a loaded runner is exactly the
condition under which you want the regression test working.

Assert across a window instead, so the window itself is the detector:

```rust
// RIGHT: any violation at any point inside the window is a failure.
for _ in 0..100 {
    assert_eq!(
        device.camera_state().await.unwrap(),
        CameraState::Exposing,
        "the superseded capture's drain released the running exposure's slot"
    );
    tokio::time::sleep(Duration::from_millis(5)).await;
}
```

A longer window can only make the bug easier to catch, never harder — the
opposite of a nap, which gets weaker as the machine gets slower. Give the
assertion a message naming the invariant, since the interesting failure is
about *which* state was observed, not about a bare equality.

That holds only while nothing the window depends on is itself on a timer.
Whatever keeps the watched state alive for the window — here, the second
exposure that has to stay `Exposing` — is held until the test releases it,
never by a delay. A delay runs on the wall clock, so a runner that stalls for
longer than it ends the state legitimately and fails a correct build. The
camera mocks of `svbony-camera` and `zwo-camera` have no capture delay for
that reason: `MockCameraHandle::hold_captures()` returns a guard, and while it
lives a capture stays in its integration, ending early only on what ends that
driver's own wait: an abort in both, a stop in `zwo-camera`, a camera found
gone in `svbony-camera`. A `zwo-camera` capture finds its camera gone at the
readout, so a test of that drops the guard after the camera leaves. Dropping
the guard releases the capture, so a failed assertion releases it too and is
reported at once. A test that proves an abort ended a
capture keeps the guard alive until it has seen the capture end; dropped
earlier, the release would end the capture and the test would pass with the
abort lost.

The camera mocks hold their other calls the same way: `svbony-camera`'s
`hold_open()` keeps a connect inside the camera's open until a second connect
has been admitted behind it, and `qhy-camera`'s `hold_parameter_reads()` keeps
a property read inside the SDK until another task has run. Where the timer is
the driver's own and cannot be held — a guide pulse ends at its wall-clock
deadline — the test asks for a pulse longer than its test target may run, so
no stall the test survives can end it (`pulse_guide_reports_in_flight`,
`services/zwo-camera/src/camera.rs`).

Prove such a test earns its name: reintroduce the defect it targets and watch
it fail. For a nap-based test, also delay the code under test (a temporary
`sleep` right before it) to model a loaded runner — with the bug present and
its commit delayed 200 ms, a nap version of
`a_superseded_capture_does_not_release_the_new_exposures_slot`
(`services/zwo-camera/src/camera.rs`) passes, which is why that test watches
a window.

Where the thing you want to wait on *can* be made observable instead, prefer
that over any timing: a simulation-only, read-only counter on the fake
backend is cheaper to reason about than a window, and turns the negative back
into a signal you can wait for.

#### 6.10 Reproducing a Nap Flake That Will Not Reproduce

A nap-based test reported flaky in CI will usually pass every time you run
it locally — hundreds of times, on the same commit. That is not evidence the
report was noise, and re-running is not a test of anything.

`#[tokio::test]` builds a **current-thread** runtime unless told otherwise.
The test task and the code under test share one thread and interleave only at
await points, so on an unloaded box the schedule is *deterministic*: the same
sample lands at the same place in the same cycle on every run. A flake of this
class is not a low-probability event you can wait for — it is a different
schedule you have to construct. Looping the test explores nothing, and loading
the machine is a blunt way to shift phase that mostly just adds noise.

Construct it instead, by injecting latency at the fake's I/O boundary — a
`sleep` in the test double's send/receive path, ideally behind an env var so
the knob is temporary and never ships:

```rust
async fn send_frame(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
    // TEMPORARY: model a contended runner stretching each wire op.
    let delay_ms = match std::env::var("RP_WIRE_MS") {
        Ok(v) => v
            .parse::<u64>()
            .expect("RP_WIRE_MS must be an integer number of milliseconds"),
        Err(_) => 0,
    };
    if delay_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
    }
    self.state.lock().await.process_command(bytes);
    Ok(())
}
```

Note the `expect`. Unset means no delay, which is the normal path — but a
value that is *set and unparseable* must be loud, because the quiet
alternative is this section's own failure mode one level up: mistype
`RP_WIRE_MS=10ms`, get no latency injected, and watch a sweep come back clean
across every value. That reads as "the rewrite is load-independent" when it
actually means the experiment never ran.

This stretches the code under test *across* the sample point, which is the
condition a loaded runner produces and an idle one never does. Then sweep the
latency rather than picking one value — the interesting failures cluster in a
band, and a single guess usually misses it. On a nap version of
`pause_background_polling_stops_wire_traffic_and_resumes_on_drop`
(`services/star-adventurer-gti/src/manager.rs`), the sweep turns one
unreproducible CI sighting into a table: clean at 0 ms and 3 ms, then
failing at 5, 10 and 20 ms with the exact error of the CI failure.

Keep the knob while you verify the rewrite, because it is what proves the new
test is load-independent rather than merely differently-timed: the window
version must stay green across the whole sweep *and* still fail across the
whole sweep once you reintroduce the defect. A rewrite verified only at 0 ms
has been checked in exactly the condition that never flaked.

Then revert it. The knob is scratch, not a feature: nothing in the tree ships
an env-var-driven sleep in a transport double, and a fake that can be slowed
from the environment is a fake that can be slowed *accidentally*, on CI, by a
stray variable. The sweep is finished before you push — check `git status`
and confirm the only files staged are the test you rewrote and its
documentation.

One trap when scripting the sweep: `cargo test`'s `--exact` matches the
**full** test path, so a bare function name matches nothing — and the binary
then prints `test result: ok. 0 passed`, which a `grep "test result: ok"`
reads as success. A sweep that silently ran zero tests looks exactly like a
sweep that passed.

Assert the count, not the word. Build the test binary once and drive it
directly — a sweep runs the test dozens of times, and going through
`cargo test` each iteration re-resolves the workspace for no benefit:

Placeholders are shell variables, not `<angle brackets>` — a bare `<crate>`
is input redirection, so a pasted snippet fails on the placeholder rather
than on anything you did:

```sh
CRATE=star-adventurer-gti                       # package name
CRATE_SNAKE=star_adventurer_gti                 # underscored: the binary's prefix
TEST=manager::tests::the_full_test_path         # full path, not a bare fn name

cargo test -p "$CRATE" --features mock --lib --no-run          # build once
BIN=$(ls -t "target/debug/deps/${CRATE_SNAKE}"-* | grep -v '\.d$' | head -1)

out=$("$BIN" "$TEST" --exact 2>&1)
echo "$out" | grep -q "test result: ok. 1 passed" || { echo "FAIL: $out"; exit 1; }
```

`ls -t | head -1` takes the most recently built binary, so build immediately
before the sweep — a stale binary from an earlier branch is another way to
sweep something that isn't the code under test.

`1 passed` cannot be satisfied by a filter that matched nothing, which is the
whole point — `ok` can.

Mind which side of the fake's action an injected sleep sits on. The `RP_WIRE_MS`
example above puts it before `process_command`, so the command itself acts late — a
slow *send*. A host that is slow to *notice* a reply is the other case: the
device acted on time and only the reply is read late, so the sleep belongs in
`recv_frame`, after the action. Timing bugs live in exactly that difference:
a sample dated on receipt carries however late the reply was read into
every value derived from it. That case is not scratch:
star-adventurer-gti's mock keeps a permanent `reply_delay` knob for it — a
struct field a test sets, like the mock's other fault knobs, never an
environment variable.

#### 6.11 Compute Log Field Values Before the Macro, Not Inside It

**A value that a log macro's field expression computes normally runs in no
test at all.** Anything that does real work belongs in a `let` above the
macro; pass the binding as the field.

```rust
// WRONG: runs in no test, and first runs in production at 2 a.m.
debug!(elapsed_ms = start.elapsed().as_millis(), "frame arrived late");

// RIGHT
let elapsed_ms = start.elapsed().as_millis();
debug!(elapsed_ms, "frame arrived late");
```

A `tracing` event expands to `if enabled { ... valueset_all!(...) }` with the
field expressions *inside* the branch, and the workspace does not enable
`tracing`'s `log` feature, so the disabled arm expands to nothing at all.

`enabled` is false in a test binary for either of two reasons. A binary in
which no test installs a subscriber — the normal case, and what §6.8 asks for
— leaves `tracing`'s process-global max level at its initial `OFF`, so the
level check alone blocks every callsite before any interest is consulted. A
binary in which some test *does* install one raises that max level for the
whole process, so callsites at or above the installed level can run — but
which ones, in which tests, then turns on the registration order that makes
§6.8 unsound. Neither state is something to write code against: assume the
expression does not run.

Three consequences:

1. **Normally no test executes it.** A panic, a saturating conversion, a lock
   taken re-entrantly, an expensive call in a hot loop, or a `Display` impl
   that misbehaves stays invisible to the entire suite, and surfaces the
   first time an operator sets `RUST_LOG=debug` — which under
   [tenet 2](../workspace.md#project-tenets) is unattended, mid-session.
2. **Coverage counts the line as uncovered** — whatever the expression does,
   the zero-cost adapters below included. Diff coverage is scored as a
   percentage of the diff, so a couple of such lines in a large change are
   noise, while on a small one they can be the whole gap. Hoisting is a
   legitimate way to close that gap; a coverage exclusion never is (see
   [coverage.md](coverage.md)).
3. **The value is computed at a moment you did not choose** — after the
   subscriber's filtering work — which matters to anything reading global
   state. `std::io::Error::last_os_error()` is the clear case: read errno
   before the macro, or the subscriber runs between the failing syscall and
   the read (`send_sigterm` in `crates/bdd-infra/src/lib.rs`).

**Where the line is.** Hoist when the expression allocates, performs I/O or a
syscall, reads process-global state, or can fail or saturate. Leave it inline
when it is a borrow or a zero-cost `Display` adapter — `%path.display()`,
`%humantime::format_duration(d)`, `len = buf.len()` — where laziness is the
whole point and there is nothing that can go wrong. The trigger is the work
the expression does, not the coverage line it leaves: do not churn existing
adapter call sites to buy patch percentage.

#### 6.12 A Test of a Deadline Runs on Paused Time

When the code under test has a deadline (a bounded wait, a timeout, a retry
budget), a test that exercises it on real time bets that the host never
stalls for longer than the test's slack. A pool VM loses that bet. When the
host deschedules the VM, every guest thread stops at once, the test's sleep
and the code's deadline come due together, and whichever task the runtime
polls first decides the verdict. On real time, rp-auth's gate tests
(`crates/rp-auth/src/verifier.rs`) would queue two requests behind a 200 ms
gate wait, then give the request ahead of them 100–150 ms of real time to
finish; on a Windows pool VM under host contention the wait expires first,
and the test gets a correct `Busy` it does not expect.

Put the deadline on tokio's clock and the test on paused time:

- **In the code**, measure the deadline with `tokio::time::Instant`, the
  clock its `timeout` already runs on. It is `std::time::Instant` in
  production. Under `#[tokio::test(start_paused = true)]` it follows the
  paused clock, so the deadline passes only when the test advances it;
  `std::time::Instant` silently ignores `tokio::time::advance()`.
  `crates/rusty-photon-tls/src/server.rs` does the same.
- **In the test**, move time with `tokio::time::advance()` and wait on
  events, not sleeps. While a `spawn_blocking` task is in flight on the
  current-thread runtime, the paused clock does not auto-advance, so a
  `tokio::time::sleep` in the test never returns. Have the blocking work wake
  the wait instead, for example with a `watch` counter it bumps.
- **After `advance()`, yield once more before asserting a negative.** The
  advance fires the timers that came due, but the test body is polled again
  before the tasks those timers woke. Without an extra `yield_now()` the
  assertion samples too early, which is §6.9's failure in virtual time. With
  a "queued request never joins the in-flight check" bug reintroduced, the
  rp-auth test caught it in 63 of 100 runs without the yield and in 100 of
  100 with it.
- **Keep real sockets out of a paused-time test whose verdict needs their
  replies.** When the runtime parks, the paused clock polls I/O once
  without waiting. If nothing is ready it jumps to the next timer, so a
  loopback reply the kernel has not reported yet loses to whatever timeout
  is pending. Linux has usually reported it by then; the macOS runners
  often have not. Run `wait_until_ready`'s loop on paused time against a
  canned 503 on loopback, and it makes 60 attempts on Linux but between 4
  and 22 on macOS, the rest lost to its 10 s attempt timeout in virtual
  time. A peer that answers 2 ms late from another thread gives the same
  loss on Linux: 3 attempts. Split the timed loop from the I/O, test the
  loop against a probe that opens no socket (`retry_until_ready` in
  `crates/bdd-infra/src/tls_auth.rs`), and test the I/O on real time. A
  paused-time test whose peer is meant to stay silent is fine: there the
  jump to the timeout is the behaviour under test.

A CPU hog does not reproduce this class of flake, because the scheduler still
runs a waking thread promptly: forty busy loops on the test's CPU gave 0
failures in 20 runs. Freeze the whole process instead, which is what the
hypervisor does to the VM:

```sh
"$BIN" "$TEST" &
pid=$!
while kill -0 "$pid" 2>/dev/null; do
  kill -STOP "$pid"; sleep 0.15; kill -CONT "$pid"; sleep 0.06
done
wait "$pid"
```

With 150 ms freezes every 60 ms, the gate tests on real time failed 8 of 100
runs; on paused time they passed 100 of 100, and 40 of 40 with 500 ms
freezes.

#### 6.13 A Test-Only API Is a `test-util` Feature

A library API that only tests may call goes behind a `test-util` Cargo
feature, so that a production caller fails to compile instead of relying on
review to catch it. `SharedTransport::reconnect_now` in
`rusty-photon-shared-transport` is the example: nothing can join the attempt
it starts, so a production caller would reopen teardown races.

- **Cargo.** Declare `test-util = []`. Gate the API and anything only it
  uses with `#[cfg(feature = "test-util")]`. The crate's own tests reach the
  feature through a dev-dependency on the crate itself:
  `name = { path = ".", features = ["test-util"] }`. Cargo turns it on for
  this crate's tests and never for a dependent's build. Run
  `cargo ci repin-bazel-lock` afterwards, as for any manifest edit.
- **Bazel.** Add a `testonly = True` twin of the library with
  `crate_features = ["test-util"]`, and build every test target against it,
  the unit test included (`crate = ":<lib>_test_util"`). `testonly` makes a
  production target that depends on the twin an analysis error.
- **Not `required-features`.** Gating the test targets with
  `required-features` instead makes Cargo skip them silently when the
  feature is off, so a test suite can stop running without failing.

The evidence that the gate holds is negative:
- point a test target at the production library, and the build fails with
  E0599;
- add a non-`testonly` library depending on the twin, and Bazel refuses it at
  analysis;
- `cargo build -v -p <a dependent>` shows the crate compiled without
  `--cfg feature="test-util"`.

#### 6.14 A Store-Order Race Is Built With `HoldingFactory`

A driver stores what a request brought back after its turn on the wire
ends, so a poll that read the device before a command can store after the
command's value. The driver refuses the poll's older value ([Values that
carry their time](../workspace.md#values-that-carry-their-time)). The unit
test that proves it has to put the two stores in that order every run, not
wait for a loaded host to do it. `transport-doubles`'s `HoldingFactory` does
that. It wraps the driver's mock factory, holds back the reply to one
request, says when the reply is held, and lets it go when the test says.
The `manager.rs` test modules of the six polling serial drivers have such
tests; `services/dsd-fp2/src/manager.rs` has the shortest one:

```rust
let factory = Arc::new(HoldingFactory::new(MockTransportFactory::default()));
// ... a manager on `factory`, polling every 20 ms, and a session ...

// A poll's request is on the wire. The device has it, so its reply is decided.
factory.hold_next_reply_to(Fp2Codec.encode(&Command::GetLight));
factory.reply_held().await;

// With the cache held, the poll reads its reply and waits on the lock. The
// command goes on the wire behind it and stores first.
let mut cache = snap.write().await;
factory.release_reply();
let (reply, timing) = session.request_timed(Command::SetLight(true)).await.unwrap();
reply.parse_ok().unwrap();
cache.store_light_on(true, timing.received_at);

// The poll stores next. Its next request shows it has stored.
factory.hold_next_reply_to(Fp2Codec.encode(&Command::GetMotorState));
drop(cache);
factory.reply_held().await;
assert_eq!(snap.read().await.light_on.value(), Some(true));
factory.release_reply();
```

- **Arm with the frame's leading bytes.** `hold_next_reply_to` takes bytes:
  a literal such as `b"PA"`, or the driver's codec encoding the command
  (`Codec::encode`). A frame that starts otherwise passes and leaves the arm
  set, so a command sent between polls does not take it.
  `hold_next_reply` holds the next reply read, whatever frame went out
  before it. It is for a device that sends frames unasked, which
  `gemini-powerbox-adv3-driver`'s hub does.
- **The hold sits before the reply is read.** The device has the request,
  so the mock's answer is the one it gives at that moment. Arming again
  while a reply is held arms the next match, so a test can arm the poll's
  next request before it lets the held one go, as `pa-scops-oag`'s do.
- **The next request is the sign.** Once the poll sends its next armed
  request, its store is done. The test waits on that event, not on a sleep
  (§6.9). `reply_held` fails with "no request reached its reply in 10s"
  (`HOLD_DEADLINE`) when no request comes. That is a failure deadline, not a
  duration.
- **Prove the test can fail.** Remove the driver's order check, making the
  store unconditional, and the test must fail.

---

### 7. Migration Strategy: From Integration Tests to BDD

When migrating existing integration tests to BDD:

1. **Group related tests into features.** Multiple `test_device_*` functions testing connection become scenarios in `connection_lifecycle.feature`.

2. **Extract the behavioral pattern.** A test like `test_focuser_position_not_connected` becomes:
   ```gherkin
   Scenario: Position read fails when disconnected
     Given a device that is not connected
     When I try to read the focuser position
     Then the operation should fail with a not-connected error
   ```

3. **Keep unit tests for protocol and serialization.** These have no behavioral story to tell -- they verify data encoding. BDD adds no value here.

4. **Keep property tests alongside BDD.** Property tests verify invariants across random inputs. BDD scenarios test specific, documented behaviors. They complement each other.

5. **Delete the migrated integration test** once the BDD equivalent is passing and covers the same behavior.

---

### 8. Naming Conventions Summary

| Element | Convention | Example |
|---|---|---|
| Feature file | `snake_case.feature`, named by concern | `safety_evaluation.feature` |
| Feature title | Title case, names the concern | `Feature: Safety evaluation rules` |
| Scenario title | Sentence case, states the outcome | `Scenario: Device starts disconnected` |
| Step definition file | `snake_case_steps.rs` | `connection_steps.rs` |
| Step function name | `snake_case`, describes the action | `fn monitoring_file_containing(...)` |
| Unit test function | `test_<component>_<behavior>` | `fn test_focuser_position_not_connected()` |
| Test data file | Descriptive name in test directory | `tests/config.json` |

---

### 9. Checklist: Adding a New Feature

When adding a new feature to a service:

1. Read the service's design document (`docs/services/<service>.md`)
2. Write feature file(s) describing the new behavior in Gherkin
3. Implement step definitions, reusing existing steps where possible
4. Add new fields to the World struct if needed
5. Write unit tests for any new protocol commands or serialization
6. Write property tests if the feature has invariants over arbitrary input
7. Run `cargo build --all --quiet --color never`, `cargo test --all --quiet --color never`, `cargo fmt`
8. Update the design document if behavior described there has changed

---

### 10. UI / Browser-Facing Service Testing (server-rendered HTMX apps)

**Applies to:** `ui-htmx` and any future server-rendered, HTMX-based
browser-facing service. The evidence behind the options §10.6 rejects —
the Playwright evaluation among them — is in the archived plan
[`docs/plans/archive/ui-testing.md`](../plans/archive/ui-testing.md).

#### 10.1 The model: three proof obligations, one BDD suite

A server-rendered HTMX app has no client state machine or virtual DOM, and
little or no hand-written JavaScript (`ui-htmx` carries one script,
`framing.js`, the framing view's drag and zoom) — its interactivity is a thin,
declarative contract:

```
browser-observable behavior = f( bytes the server sent , htmx.min.js (+ the app's own scripts) , browser engine )
```

`htmx.min.js` and the app's own scripts are the same embedded files on every
OS, and the browser engine is the end user's device. So behavior can differ across *server* OSes only if the
*server's bytes* differ. That decomposes into three obligations, each with a
different tool — and **all three live inside the same cucumber-rs BDD
scenarios**, not a separate test type:

| # | Obligation | Question | Tool |
|---|---|---|---|
| P1 | Output correctness | Does the server emit the *right* markup + `hx-*` wiring? | `scraper` DOM assertions (§10.2) |
| P2 | Output OS-invariance | Is the output *identical* across OSes? | `insta` byte-equivalence snapshots (§10.3) |
| P3 | Output → behavior | Does real htmx *execute* it — swap lands, poll terminates, click works? | `thirtyfour` browser layer (§10.4) |

P3 establishes "this structure ⟹ this behavior" once; P2 establishes "every OS
emits that structure"; transitively, behavior is correct on every OS without a
browser on every OS. P1 independently proves the structure is *correct* (P2
alone would pass if every OS were identically wrong).

#### 10.2 Layer A — `scraper` DOM assertions (P1)

The everyday suite: runs on every OS leg via BDD, deterministically, no
browser. Replace `String::contains` substring checks with CSS-selector
assertions — a substring match is false-positive-prone and blind to attribute
order, boolean attributes, or malformed tags.

- **`!Send` discipline is load-bearing.** `scraper::Html` is `!Send` (it holds
  `Rc`s). Parse the borrowed HTML string, select, extract **owned** data, and
  drop the parsed tree — all inside a synchronous helper function — before
  returning to an `async` Then-step. Never store a parsed `Html`/`Selector` in
  a `Send` World struct or hold one across an `.await`. See
  `services/ui-htmx/tests/bdd/dom.rs` for the pattern: every helper takes
  `&str`, returns owned `String`/`bool`/a small owned struct, and is fully
  synchronous.
- **Thin DOM-driven request helpers, not an htmx simulator.** Build helpers on
  `reqwest` + `scraper` that *submit the rendered form* (read fields/hidden
  inputs and the actual `hx-post` URL from the HTML), *follow the rendered
  link* (its `hx-get` URL), and *poll* an endpoint discovered from the DOM —
  never hardcode a URL the server happens to use today. Send htmx's full
  request header set (`HX-Request`, `HX-Target`, `HX-Trigger`,
  `HX-Trigger-Name`, `HX-Current-URL`) so captured fragments match what a
  browser would actually send. Do **not** build a general model of
  `hx-swap`/`hx-target`/`HX-*` semantics — that's "testing your simulator";
  route real client-transformation behavior to Layer C instead.

#### 10.3 Layer B — `insta` cross-OS snapshots (P2)

Snapshot the **server response bytes** (full pages + `HX-Request` swap
fragments) captured by the existing non-browser BDD path — the
cross-OS-comparable artifact, since a browser DOM only runs on one OS and
reserializes what it received.

- **Explicit snapshot names.** `insta`'s auto-naming is murky inside a
  cucumber step; always name snapshots explicitly (see
  `services/ui-htmx/tests/bdd/snapshot.rs::assert_html`).
- **External `.snap` files**, not inline, under `tests/snapshots/` — readable
  diffs. Pin `*.snap text eol=lf` in `.gitattributes` (the CRLF hazard, not
  fixed by insta filters).
- **`add_filter` regexes scrub run-varying tokens** (ephemeral ports, temp
  dirs, correlation IDs) so one committed golden compares on every OS. Skip
  snapshotting output that is *inherently* OS-varying (e.g. an OS-specific
  `os error N` string in a connection-refused banner) — that's what Layer A's
  DOM check is for.
- **Runtime snapshot-path resolver, not a static BUILD.bazel string.**
  `INSTA_WORKSPACE_ROOT` can't be interpolated at Bazel analysis time. Resolve
  the snapshot directory at runtime from `TEST_SRCDIR`/`TEST_WORKSPACE`
  (Bazel runfiles) falling back to `$CARGO_MANIFEST_DIR/tests/snapshots`
  (Cargo) — see `snapshot_dir()` in `services/ui-htmx/tests/bdd/snapshot.rs`,
  which mirrors `services/ppba-driver/tests/translations.rs`'s
  `locate_i18n_dir()`.
- **Bazel wiring:** `data += glob(["tests/snapshots/**"])` on the `bdd`
  target so goldens reach the runfiles tree, and `env += {"INSTA_UPDATE":
  "no"}` — Bazel does not propagate `CI`, so compare-only must be forced
  explicitly (the sandbox is read-only anyway).
- **Updates are Cargo-local only.** `cargo insta review` / `accept`, then
  commit — never attempt to update a snapshot under Bazel/CI.

#### 10.4 Layer C — `thirtyfour` real-browser tests (P3)

A **small**, advisory set of scenarios for behavior only a real browser can
prove (a swap actually lands, a poller fires then terminates, streaming
teardown doesn't zero out coverage, an engine lays a page out within its
boxes).

- **Gate with a cucumber tag + runtime env var, never a cargo feature.** Tag
  scenarios `@browser` and filter them out of the default suite unless
  `UI_BROWSER_TESTS=1` is set, in the same closure that filters `@wip` (see
  `docs/skills/testing.md` §2.7 and `services/ui-htmx/tests/bdd.rs`). A cargo
  feature would be flipped on by `--all-features` runs and drag browser flake
  into the required gate; `thirtyfour` itself stays an always-compiled
  dev-dep, which is harmless.
- **The engine is picked at run time, and its WebDriver server is an
  external system tool**, exactly like OmniSim/ConformU. `UI_TEST_BROWSER`
  names the engine, and a variable per tool names its binary (else `PATH`),
  so CI and a developer's run differ only in paths:

  | `UI_TEST_BROWSER` | Server | Browser |
  |---|---|---|
  | `firefox` (default) | geckodriver (`GECKODRIVER_BINARY`) | headless Firefox (`FIREFOX_BINARY`) |
  | `webkit` | WebKitGTK's `WebKitWebDriver` (`WEBKITWEBDRIVER_BINARY`) | `WEBKIT_BROWSER_BINARY`, started with `WEBKIT_BROWSER_ARGS` (MiniBrowser and `--automation` in CI) |
  | `safari` | Apple's `safaridriver` (`SAFARIDRIVER_BINARY`) | Safari, which macOS starts |

  The server runs in **its own process group** (`process_group(0)` on unix)
  with `kill_on_drop`. The process group is what makes teardown tractable —
  the server leads it, and a browser it starts as its child (Firefox,
  MiniBrowser) inherits it with its own processes, so the whole tree can be
  reaped with one `killpg` and an orphan check can be scoped to *that group*
  (it can never match a developer's own browser). See
  `services/ui-htmx/tests/bdd/browser.rs::BrowserSession`.
- **The server's port is one it holds** (§5.12). geckodriver binds `--port 0`
  and announces the port. `WebKitWebDriver` binds `--port=0` and announces
  nothing, so the harness reads the port its process listens on from
  `/proc`. `safaridriver` is told a band port (§5.1): its HTTP server runs
  in an XPC service macOS starts, outside the harness's processes, and safaridriver(1)
  says it "will exit immediately with a non-zero return code" when the port
  is in use, so the port is its server's only while safaridriver still runs
  once the port answers.
- **An engine's limits are tags, filtered in `tests/bdd.rs`**, never a step
  that passes by doing nothing: `@touch` (touch pointers, which WebKit's
  WebDriver simulates on iOS alone — WebKitGTK's automation session has
  mouse, keyboard and wheel input only) runs in Firefox alone, and
  `@browser-process-group` (the orphan scan) does not run in Safari, which is
  not the server's child. Safari's one-session-at-a-time rule (Apple's
  "About WebDriver for Safari") makes a Safari run's `@browser` scenarios
  serial (`which_scenario`). cucumber's own `--name` or `--tags` replaces
  that filter rather than narrowing it (its `filter_run` evaluates the
  harness's closure only when neither is given), so a run that picks
  scenarios with either gets no engine filtering: name only scenarios the
  engine can run.
- **Layout is asserted as geometry, in each engine.** A DOM assertion sees
  the markup, not where an engine puts a box, and engines lay some CSS out
  differently (a box that forms its own formatting context beside a
  full-width float goes below it or beside it at no width). A layout step
  reads boxes in the page (`getBoundingClientRect`, through `rects_of`), not
  through WebDriver's Get Element Rect, which `WebKitWebDriver` refuses as
  "not interactable" for an element the pointer cannot hit (a
  `pointer-events: none` box, an SVG group). It asserts that a box has an
  area and lies within its container or the viewport, with a pixel of slack
  for rounding, and names the engine and both boxes when it fails. Every
  engine gets the same 1280 × 800 window, so a step measures each on the same
  page. Show the step fails on the fault it exists for: `layout.feature`'s
  goal-chip step fails in WebKit with `legend + * { clear: both; }` taken out
  of `app.css`.
- **Teardown ordering is load-bearing:
  `driver.quit() → stop the service under test → stop its dependencies`.** A
  live browser session holds an open connection to the server; stopping the
  server first blocks its graceful shutdown, which costs the 5s SIGKILL grace
  and skips `atexit` — meaning **no `.profraw` is written and BDD coverage is
  silently lost** (the same hazard as §5.4, but the browser removes the
  in-process escape hatch: `driver.quit()` is the only lever). This is
  especially sharp for SSE/streaming endpoints, which never close on a
  shutdown signal ([axum issue 2673](https://github.com/tokio-rs/axum/issues/2673))
  — an open SSE connection can block
  graceful shutdown for seconds where a plain request blocks for ~0.1s.
- **Poll, never snapshot-once.** Set the WebDriver implicit wait to zero and
  poll explicitly (bounded retries, no wall-clock `sleep` beyond the poll
  interval) for every assertion that depends on an async htmx swap or SSE
  push — a single point-in-time read races the swap. See `wait_present` /
  `wait_text_contains` / `wait_url_contains` in `browser.rs`.
- **No async `Drop`.** `thirtyfour`'s `WebDriver` has none — always
  `driver.quit().await` explicitly; relying on `Drop` can deadlock the async
  executor mid-teardown.
- **Capture failure artifacts (screenshot + page source) before any
  reap/quit**, to an **absolute** path (Bazel's `TEST_UNDECLARED_OUTPUTS_DIR`
  when set, else the OS temp dir) — a path relative to the original cwd
  breaks under Bazel's package-dir chdir.
- **The engines of the devices the UI is run from; one server OS.** The
  server's OS needs no browser: cross-OS coverage rides Layer B (identical
  server bytes ⇒ identical behavior). The browser engine is the operator's
  device, and the UI is run from iPad Safari, whose engine is WebKit. So the
  scenarios run in Gecko (headless Firefox) and in WebKit (WebKitGTK's
  MiniBrowser under `xvfb-run`), both on Linux, and weekly in real Safari on
  a hosted macOS runner, the WebKit release Apple ships and iPad Safari
  runs. WebKitGTK is WebKit's engine at Ubuntu's release of it, which can
  trail Safari's; the weekly run covers the difference. An engine joins for
  a device the UI is run from, not for coverage's sake.

#### 10.5 Gating & CI

- **Default/required suite** (Cargo + Bazel, every OS leg + the Pi): Layers A
  + B only. Deterministic, no browser, full server-byte coverage.
- **`@browser` stays advisory**, run on dedicated scheduled jobs
  (`schedule` + `workflow_dispatch`, modeled on `scheduled.yml`'s Miri job),
  each with a `notify-on-failure` job that opens-or-updates a tracking issue
  rather than reopening a closed one: the nightly
  (`ui-browser-nightly.yml`), a matrix leg per Linux engine, and the weekly
  Safari job (`ui-browser-safari-weekly.yml`) on a hosted macOS runner.
  Each files when its job fails or times out (`timeout-minutes` ends a job
  "cancelled", which `failure()` does not count), and a superseded run
  files nothing. Nor does a weekly Safari job GitHub cancels in its queue
  for want of a macOS runner, which also concludes "cancelled": its
  notifier names the job to the `tracking-issue` action, which reads from
  the job's record whether it had a runner.
- Promote a *specific* `@browser` behavior to required only once it's the
  **sole** proof for something Layers A/B structurally cannot see (OOB swaps,
  response-header retargeting, SSE) and it's been stable for a defined
  sustained-green window — don't promote the whole layer wholesale.

#### 10.6 What not to build

- **A hand-rolled htmx simulator** modeling `hx-swap`/`hx-target`/`HX-*`
  semantics — you'd be testing your simulator, with a re-validate-on-every-
  htmx-bump tax. Keep Layer A's request helpers thin; route real
  client-transformation behavior to Layer C.
- **In-process unit-test snapshots** of rendered pages — a second test
  re-rendering the page duplicates the behavioral contract and cuts against
  BDD-as-source-of-truth. Snapshots ride the BDD scenarios (§10.3).
- **Playwright** (or any browser runner requiring a Node.js toolchain) in this
  Rust/Bazel/`crate_universe`-single-source-of-truth workspace — re-evaluate
  only if an official, Node-free, v1.0+ Rust binding lands.
- **A browser on every server OS**, or an engine no device the UI is run
  from uses — see §10.4's last point.

---

## References

- [AGENTS.md](../AGENTS.md) -- Rule 7 (prefer `unwrap()`) and Rule 8 (test smallest functionality)
- [Pre-push skill](pre-push.md) -- Running the full CI quality-gate suite before pushing
- [ASCOM Alpaca reference](../references/ascom-alpaca.md) -- Protocol details for ASCOM device tests
