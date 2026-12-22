@browser
Feature: Real-browser behavior
  These scenarios drive a real browser via WebDriver to prove the one thing
  the server-output layers cannot: that the vendored htmx.min.js actually
  loads and executes the declared swaps in a browser engine (obligation P3).
  They are advisory and gated behind UI_BROWSER_TESTS=1, and run in each
  engine the scheduled jobs drive (Gecko and WebKit on Linux nightly, Safari
  on macOS weekly) — the server-bytes layers (P1 correctness, P2
  OS-invariance) carry the cross-OS guarantee, so behavior proven correct
  here holds on every server OS without a browser on each.

  Scenario: The stream page renders in a real browser
    Given a running rp orchestrator with an empty roster
    And a BFF pointed at rp
    When I load the stream page in a browser
    Then the browser renders the activity stream

  # rp replays its retained history to a fresh subscriber, so the card arrives
  # whether the flip lands before or after the browser's EventSource connects.
  Scenario: An rp event lands in the feed through htmx's SSE swap
    Given a running rp with a stub safety monitor and an empty roster
    And a BFF pointed at rp
    When I load the stream page in a browser
    And the safety monitor reports unsafe on rp
    Then the browser's feed shows a card mentioning "Safety: UNSAFE"

  # Quitting the browser before stopping the BFF lets the BFF shut down
  # gracefully, so it runs its atexit handler and flushes coverage.
  # Reversing the order would block the BFF on the browser's held connection until
  # the 5s SIGKILL grace and silently zero its BDD coverage (testing.md §5.4).
  Scenario: The BFF flushes coverage on graceful shutdown with a browser attached
    Given a running rp orchestrator with an empty roster
    And a BFF pointed at rp
    When I load the stream page in a browser
    And I quit the browser and then stop the BFF
    Then the BFF shuts down gracefully before the 5s SIGKILL grace elapses

  # The worst case — the WebDriver server dies without telling its browser to
  # quit (a panic/timeout, or the Firefox<152 SIGTERM bug). The kill-the-tree
  # reaper (killpg of the server's process group) must still leave zero
  # orphans, and failure-triage artifacts must land at an absolute path first.
  # Linux-only: the orphan scan reads /proc, and a browser the server starts
  # as its child is in the group. Safari is started through macOS, outside
  # the group, so a Safari run leaves this scenario out (tests/bdd.rs);
  # forcing it on macOS or Windows fails loud rather than silently passing.
  @browser-process-group
  Scenario: A crashed browser session is reaped with no orphaned processes
    Given a running rp orchestrator with an empty roster
    And a BFF pointed at rp
    When I load the stream page in a browser
    And the WebDriver server process is killed and the session is reaped
    Then the reaper leaves no orphaned browser processes
    And the failure artifacts were captured at an absolute path before the reap
