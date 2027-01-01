# Contributing to rusty-photon

Bug reports, fixes, features and documentation corrections are welcome.
This page says how a change gets from your machine onto `main`. The rules
every change follows, whoever writes it, are in
[docs/AGENTS.md](docs/AGENTS.md): read them first. The rule numbers below are
that file's.

## Before you write code

- **A small fix or a documentation correction:** open a pull request.
- **A feature, or a change in what a service does:** open an issue first and
  agree the design there. The project works design-first: the service's
  design document (`docs/services/<service>.md`) changes first, then the
  tests, then the code
  ([development-workflow.md](docs/skills/development-workflow.md)). Agreeing
  the design in an issue keeps you from writing code for a design that then
  changes.
- **A bug:** open an issue that names the service, the commit or release you
  run, the platform, what you did, what you expected and what happened.
- **A question:** open an issue.

The [project tenets](docs/workspace.md#project-tenets) rank above feature
work. The third matters most to driver work: nothing that runs when a service
starts, connects or reconnects moves hardware.

## Building and testing

The README lists the [prerequisites](README.md#prerequisites), among them
the vendor camera SDKs, the `lld` linker on Linux and the OmniSim simulator
the BDD suites spawn, and the [build](README.md#building) and
[test](README.md#testing) commands. Before every push, run the local gate
([README § Local CI / pre-push](README.md#local-ci--pre-push)): the Bazel
build and tests, `cargo fmt`, and the two clippy passes. CI runs these checks
too, the Bazel ones on Linux and on Windows.

A pre-commit hook installs itself when Cargo first builds the workspace's
tests. From then on every commit runs both clippy passes, the format check,
the `MODULE.bazel.lock` check and buildifier
([workspace.md § Pre-commit hooks](docs/workspace.md#pre-commit-hooks)).

## What a pull request contains

- **One change**, on a branch of your fork.
- **Tests for what it changes:** unit tests, and a BDD scenario where a
  service's behaviour changes ([testing.md](docs/skills/testing.md)). The
  answer to an uncovered line is a test
  ([coverage.md](docs/skills/coverage.md)).
- **The documents it makes untrue, corrected in the same pull request:** the
  service's design document and the READMEs (rule 2).
- **Comments and documents in the present tense.** They say what the system
  does and why it is not otherwise. What was wrong before goes in the commit
  message and the pull request's description (rule 16).
- **A refreshed `MODULE.bazel.lock`** when `Cargo.lock` or a `Cargo.toml`
  changes: `cargo ci repin-bazel-lock` (rule 10).
- **For a hardware driver, what you tested on:** the device and its firmware,
  or the simulator or mock only.
- **A description** of what was wrong or missing, what changes, and how you
  verified it.

## AI-assisted contributions

They are welcome. Two things are asked:

- **Mark them.** The commit author carries the agent's name in brackets after
  yours: `Jane Doe (Claude Code) <jane@example.com>` (rule 6).
- **Answer for them.** You have run the local gate yourself, and you can
  explain the change in review.

`AGENTS.md` and `CLAUDE.md` at the repository root both lead to
[docs/AGENTS.md](docs/AGENTS.md), so an agent that reads either has the
rules.

## What happens to your pull request

1. **Its checks wait for approval.** Workflows on a pull request from a fork
   start only when the maintainer approves them, and each push needs that
   approval again.
2. **The checks run on GitHub's hosted runners**, which are slower than the
   project's own. The Windows check of a change to `rp` takes about 40
   minutes. A fork's run reads the build cache and writes nothing to it, so
   a re-run takes as long as the first run.
3. **These checks must pass:** `bazel / ubuntu-latest`,
   `bazel / windows-latest`, `stable / clippy` (which checks formatting
   too), `bazel coverage` and `coverage/coveralls`. A sixth,
   `uncovered-diff-lines`, cannot be posted on a fork's pull request and
   stays missing; the maintainer merges without it.
4. **A check can fail for a reason that is not your change.** The maintainer
   then fixes it on `main`. A re-run tests the merge with `main` that was
   made at your last push, so the fix reaches your pull request only when
   `main` is merged into your branch.
5. **Leave "Allow edits by maintainers" on.** The maintainer uses it to
   merge `main` into your branch, for such a fix or to resolve a conflict.
6. **Update a branch under review by merging `main`**, not by rebasing or
   force-pushing: those replace the commits the review was made on, and the
   reviewer can no longer see what changed since.
7. **Review.** The maintainer reviews every pull request and approves it
   before it merges; [code-review.md](docs/skills/code-review.md) says what
   a review looks for here. Each finding gets an answer: a fix, or the
   reason the code stays as it is.
8. **Merge.** Pull requests are squash-merged into one commit on `main`, and
   you are that commit's author. Its subject is the pull request's title, or
   your commit's subject when the pull request has a single commit, so write
   both in the form `main`'s history has:
   `fix(rp): a sentence that says what is true now`.

## License

rusty-photon is licensed under either of the
[Apache License, Version 2.0](LICENSE-APACHE) or the
[MIT License](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in rusty-photon by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
