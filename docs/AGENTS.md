# Agents and human operators MUST follow the rules below

1. You MUST read the relevant documentation before starting work:
   a. Read the design document for any service you are modifying (docs/services/<service>.md). For instance, filemonitor's design document is located in docs/services/filemonitor.md.
   b. Read the skill document for the type of task you are performing (docs/skills/). Specifically:
      - Developing a new feature or service: read docs/skills/development-workflow.md
      - Scaffolding a new long-running service binary, or touching a service's main.rs / shutdown handling: also read docs/skills/service-lifecycle.md
      - Writing or modifying tests: read docs/skills/testing.md
      - Pushing code or running CI checks: read docs/skills/pre-push.md
      - Writing or changing CI logic (a workflow step with more than a few commands or any control flow, a local action under .github/actions, a CI tool): read docs/skills/ci-logic.md
      - Checking code coverage, or diagnosing a red coverage check: read docs/skills/coverage.md
      - Shepherding an open pull request through CI and code review to merge readiness: read docs/skills/babysitting-prs.md
      - Reviewing a pull request, or triaging review findings: read docs/skills/code-review.md
      - Running ConformU against a physical device, or adding a record to docs/validation/: read docs/skills/hardware-validation.md
      - Archiving a completed plan (moving docs/plans/<plan>.md into docs/plans/archive/): read docs/skills/archiving-plans.md
      - Taking sky flats on a rig, or setting up sky_flat.json runs: read docs/skills/sky-flats.md

2. You MUST ALWAYS update the appropriate README and / or the appropriate design document when you make a change to a service and the change is impacting what is stated in these documents. If in doubt, re-read the docs to evaluate impact.

3. You MUST use `cargo run` when you start any service for testing.

4. You MUST ALWAYS run the local quality gate before committing your work and fix all errors and warnings from the change you've made:

   ```sh
   bazel build //... && bazel test //...                     # build + tests incl. BDD (the per-PR Bazel gate, run locally)
   cargo fmt                                                 # Bazel runs no rustfmt
   cargo clippy --all-targets --all-features -- -D warnings  # Cargo's two clippy shapes: Bazel runs no clippy
   cargo clippy --workspace --lib --bins -- -D warnings      # default-features pass — lints what --all-features cfgs out
   ```

   Read [docs/skills/pre-push.md](skills/pre-push.md) before pushing: it
   owns the full pre-push set, which checks are required, what runs
   nightly rather than per-PR, the Bazel caching and `--config=ci`
   warning behaviour, and how to reproduce the nightly Cargo safety net
   locally via `act`.

5. You MUST NEVER commit to the main branch of the git repository. ALL work MUST happen on a branch. Before making any code changes, verify you are on a feature branch. If on main, create and switch to an appropriate feature branch first. Use appropriate naming for branches such as `feature/new_feature_name` or `chore/update_dependency_x`.

6. You MUST commit changes summarizing all the changes since the last commit. For the author of the commit, use the configured username in git with ' ($AI_AGENT_NAME)' appended and the user email. For example, `git commit --author="John Doe (Kiro CLI) <john@email.com>"` if you are Kiro or `git commit --author="John Doe (Claude Code) <john@email.com>"` if you are claude code.

7. When working on unit tests, you SHOULD prefer tests that will fail with clear errors (e.g. use `result.unwrap()`, instead of `assert!(result.is_ok())`). See docs/skills/testing.md for the complete testing guide.

8. You SHOULD use test that test the smallest amount of functionality possible, while still being comprehensive in aggregate.

9. You MUST use `debug!()` log messages throughout. Only use `info!()` log messages where users will derive clear advantage from them when using the services, such as `Service started succesfully`.

10. You MUST add dependencies to the workspace Cargo.toml when more than one service has the same dependency. Cargo.toml and Cargo.lock remain the single source of truth for dependency versions; Bazel's `crate_universe` reads them, so any commit that changes `Cargo.lock` or any workspace `Cargo.toml` (the root's or a member's) MUST include a refreshed `MODULE.bazel.lock`: run `cargo ci repin-bazel-lock`, which refreshes and stages it (why: [docs/skills/pre-push.md](skills/pre-push.md#refreshing-modulebazellock)). The pre-commit hook refuses a commit whose lock does not match the staged Cargo files.

11. You MUST persist project-wide knowledge (design decisions, motivations, conventions) in the repository documentation (docs/, README.md, ADRs) rather than in local agent memory. This ensures all operators and machines share the same context.

12. Investigations on `main` MUST be read-only. To inspect old code or compare states, use commands that write to stdout (`git show <ref>:<path>`, `git diff <ref>`, `git log -p`, `git cat-file -p`) — never commands that mutate the working tree or index (`git checkout <ref> -- <path>`, `git restore --source`, `git apply`, `git stash pop`). If you genuinely need to materialize an old state (e.g. to run tests against it), do it in a throwaway worktree (`git worktree add`), not on `main`. Before declaring any investigation complete, run `git status`; if it isn't clean, surface the diff to the user rather than silently leaving staged or modified files behind.

13. Code you write or review MUST honor the project tenets in [docs/workspace.md](workspace.md#project-tenets) — in particular tenet 3, *no actuation on connect*: no code path reachable from service startup, driver connect/reconnect, config apply, or a passive/supervisory transition may physically actuate hardware (motion, homing, park slews, cover/lamp, cooler setpoints, power or dew toggles, filter moves, guide pulses). Stop-class commands (halt/abort) are permitted, and so are `rp`'s safety response to an unsafe or unreadable monitor or to a meridian flip nobody acknowledged in time or that failed (park and cover close included, at any time), the flip `rp` makes once a workflow acknowledges it, `session-runner`'s configured night schedule (everything a night does — power-up, its wedge-retry power cycle, opening the covers, cooldown, its configured runs, each session's end runs, warm-up, park, covers and power-down at its end, whether dawn, its runs being done or an unsafe spell that keeps its run paused past its grace ends it, the power-up, covers and cooldown of the session after a spell, and later re-parks — after a start of the service too), `pier-cam`'s switching of the one output its `power` block names (on by night, off by day, after a start of the service too) and a workflow's own cleanup. When reviewing a change to a connect path, handshake hook, or supervisory loop, check this explicitly.

14. When the change the user asked you for is complete, you MUST open a pull request and babysit it to merge readiness, unless the user says otherwise: push the feature branch, open the PR with `gh pr create`, then follow docs/skills/babysitting-prs.md (in Claude Code, `/babysit-pr`). Babysitting includes a code review of every new head (docs/skills/code-review.md) and a recorded response to every finding. You MUST NEVER merge the PR yourself — merging is the repo owner's decision. A subagent doing one part of a larger task, or a review, leaves this to the session that delegated the work.

15. When you review a pull request — as `/code-review` or any other reviewer — anchor every finding to what the PR is for, review a plan as a plan, and follow docs/skills/code-review.md §What to look for here. Never report predicted build, lint or format failures (CI settles those), style or naming (a breach of rule 16 is neither), or claims about external tools and crates that you have not quoted from their manual or source; never propose a sleep, retry or readiness loop to tolerate a race — report the race.

16. Code comments, design documents and every other living document MUST describe the system's current or future state — what it does, or what its design commits it to doing, and why it is not otherwise — in the present tense. They MUST NOT narrate how the system got here, and MUST NOT name an issue or pull request in place of saying what is true: that history belongs in the commit message, the pull request and the issue. Rationale stays, as a present-tense fact; a link to a record is kept only where the text would otherwise be disbelieved, and then as a full URL or `docs/` path. See [docs/workspace.md](workspace.md#living-documents-and-records) for the two kinds of document and [§Comments](workspace.md#comments) for comments.
