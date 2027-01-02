@serial
Feature: Resume (the re-entrancy contract)
  A run interrupted mid-way continues from the persisted blackboard
  when it resumes: re-execution from the root skips once-marked setup
  and picks the capture loop up at the recorded frame count instead of
  starting over. Nobody re-invokes the engine — rp keeps no session
  registry — so every resume is the engine's own: a killed engine
  resumes its run manifest on restart, an rp outage pauses the run
  until rp is back, and a safety interruption pauses it until rp's
  safety monitors read safe again.

  The safety scenario exercises rp's own machinery end-to-end: an
  unsafe SafetyMonitor reading makes rp cancel the in-flight call and
  refuse the run's gated calls, and the run waits on rp's safety
  status. The rp-outage scenario brings rp back at the address the run
  was configured for, as a real restart would. The fixture document
  (recovery_capture_loop, tests/fixtures/workflows/) plans 4 frames of
  2s each; its progress counter lives in session.frames.

  rp also tells the run of an unsafe transition that cancels and refuses
  nothing of it, and the document's on_unsafe decides what that means:
  a document whose frames need the sky (pause, the default) pauses at
  its next safe point, a wait cut short, and never starts while
  conditions read unsafe; one of darks, bias and panel flats (continue)
  carries on. The fixtures unsafe_wait_pause and unsafe_wait_continue
  count each start in session.starts, then wait with no call in flight.

  The JSON-RPC internal error (-32603), the answer to a call whose
  handler panicked, pauses nothing: rp is up, so the call is a tool
  failure, retried as its instruction says and then the run's error.
  The fixture tool_internal_error calls the provider tool
  internal_error with a retry of 2 attempts.

  Scenario: A killed engine resumes on restart without repeating recorded frames
    Given a running Alpaca simulator
    And rp is running with a camera and session-runner running the "recovery_capture_loop" workflow
    And an SSE client is watching rp's event stream
    When a run is started
    And the blackboard records at least 2 frames
    And the session-runner is killed
    And the session-runner is restarted
    Then the run reports "running" within 30 seconds
    And the run ends within 60 seconds
    And the run should report "complete"
    And the SSE stream should show between 4 and 5 "exposure_complete" events
    And the SSE stream should show exactly 1 "filter_switch" event
    And the blackboard is deleted within 10 seconds

  Scenario: An rp outage pauses the run and it completes against the restarted rp
    Given a running Alpaca simulator
    And rp is running with a camera and session-runner running the "recovery_capture_loop" workflow
    When a run is started
    And the blackboard records at least 2 frames
    And rp is killed
    Then the run reports "paused" within 10 seconds
    And the run is paused for "rp_outage"
    And the session-runner is still healthy and the blackboard is kept
    When rp is restarted
    And an SSE client is watching rp's event stream
    Then the run reports "running" within 30 seconds
    And the blackboard is deleted within 60 seconds
    And the run should report "complete"
    And the SSE stream should show only the remaining "exposure_complete" events

  Scenario: A call answered with an internal error is retried in place and then fails the run
    Given a running Alpaca simulator
    And a tool provider whose "internal_error" tool answers JSON-RPC error -32603
    And rp is running with a camera and session-runner running the "tool_internal_error" workflow
    When a run is started
    Then the run ends within 30 seconds
    And the run should report "failed"
    And the run's error should contain "JSON-RPC error -32603"
    And the tool provider should have received exactly 2 calls to "internal_error"

  Scenario: A safety interruption pauses the run and it resumes by itself once conditions are safe
    Given a running Alpaca simulator
    And a safety monitor guards the session
    And rp is running with a camera and session-runner running the "recovery_capture_loop" workflow
    And an SSE client is watching rp's event stream
    When a run is started
    And the blackboard records at least 2 frames
    And the safety monitor reports unsafe
    Then the run reports "paused" within 5 seconds
    And the run is paused for "safety"
    And the blackboard is kept
    When the safety monitor reports safe again
    Then the run reports "running" within 5 seconds
    And the blackboard is deleted within 60 seconds
    And the run should report "complete"
    And the SSE stream should show between 4 and 5 "exposure_complete" events
    And the SSE stream should show exactly 1 "filter_switch" event
    And the SSE stream should show exactly 2 "safety_changed" events

  Scenario: A run waiting with no call in flight pauses at the unsafe transition and re-runs its start once safe
    Given a running Alpaca simulator
    And a safety monitor guards the session
    And rp is running with a camera and session-runner running the "unsafe_wait_pause" workflow
    When a run is started
    And the blackboard records at least 1 starts
    And the safety monitor reports unsafe
    Then the run reports "paused" within 5 seconds
    And the run is paused for "safety"
    When the safety monitor reports safe again
    Then the run reports "running" within 5 seconds
    When the blackboard records at least 2 starts
    Then the run ends within 40 seconds
    And the run should report "complete"

  Scenario: A run of darks carries on through the unsafe transition
    Given a running Alpaca simulator
    And a safety monitor guards the session
    And rp is running with a camera and session-runner running the "unsafe_wait_continue" workflow
    When a run is started
    And the blackboard records at least 1 starts
    And the safety monitor reports unsafe
    Then the run ends within 30 seconds
    And the run should report "complete"

  Scenario: A run whose frames need the sky does not start while conditions read unsafe
    Given a running Alpaca simulator
    And a safety monitor guards the session
    And rp is running with a camera and session-runner running the "unsafe_wait_pause" workflow
    When the safety monitor reports unsafe
    And rp reports unsafe conditions within 5 seconds
    And a run is started
    Then the run reports "paused" within 5 seconds
    And the run is paused for "safety"
    And the blackboard records no starts
    When the safety monitor reports safe again
    Then the run reports "running" within 5 seconds
    And the run ends within 40 seconds
    And the run should report "complete"
