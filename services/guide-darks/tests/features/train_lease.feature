@serial
Feature: A build of the guide darks under rp's train lease
  build_guide_darks runs under one of rp's train leases on the guiding
  train, from its first call to rp to the end of its cleanup
  (docs/services/guide-darks.md § The train lease). While the lease
  holds the guide camera and the cover, rp refuses every other
  workflow's start of guiding, capture through the camera and open_cover
  at once, naming the lease, so a start of guiding cannot land between
  two darks.

  A call that names a lease_id runs under its caller's lease: each
  capture and the closing open_cover carry it, the build takes no lease
  of its own, and the lease stays the caller's. A call without one takes
  a lease of its own on the train before its checks, under the holder
  "guide-darks", claiming no mount, and releases it after the cleanup.
  Another workflow's lease on a device of the train refuses that acquire
  at once, naming the lease, before anything moves.

  The unsafe transition ends every lease, and darks are taken while
  conditions are unsafe. A build of its own lease takes it again under a
  fresh id and goes on taking darks. A build under its caller's lease
  ends at its next dark with a tool error that carries rp's refusal; the
  masters already sent stay in the guider's library.

  A scenario's tool arguments name the lease the scenario took for a
  caller as the string "the held lease". The simulated rig is the one
  the build feature describes: the guiding train `guide` holds the cover
  calibrator `flat-panel` and the simulated camera `guide-cam`.

  Background:
    Given the simulated camera and mount, the camera with 12 hot pixels
    And a running Alpaca simulator

  Scenario: A build of its own holds the guiding train under a lease of guide-darks, so rp refuses a start of guiding, and gives the lease back
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator and guide-darks registered
    And the simulated camera is covered
    When a second MCP client starts "build_guide_darks" with {"train_id": "guide", "exposures": ["1s", "2s"], "frames": 3} in the background
    Then rp lists a train lease held by "guide-darks" on train "guide", claiming no mount, within 20 seconds
    When the MCP client calls "start_guiding" with {}
    Then the error message should contain "is held by lease"
    And the error message should contain "(guide-darks)"
    When the background build answers
    Then the tool call should succeed
    And the build should have built masters of "200ms", "1s" and "2s", each of 3 darks
    And rp lists no train lease held by "guide-darks" within 10 seconds

  Scenario: A build whose train another workflow's lease holds is refused naming that lease, and nothing moves
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator and guide-darks registered
    And the workflow "calibrator-flats" holds rp's train lease on train "guide"
    When the MCP client calls "build_guide_darks" with {"train_id": "guide"}
    Then the error message should contain "is held by lease"
    And the error message should contain "(calibrator-flats)"
    And the cover should be open
    And the simulated camera should have taken no exposure
    And rp lists no train lease held by "guide-darks" within 5 seconds

  Scenario: A build under its caller's lease takes its darks under it and leaves the lease the caller's
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator and guide-darks registered
    And the simulated camera is covered
    And the workflow "night" holds rp's train lease on train "guide"
    When the MCP client calls "build_guide_darks" with {"train_id": "guide", "exposures": ["1s"], "frames": 3, "lease_id": "the held lease"}
    Then the tool call should succeed
    And the build should have built masters of "200ms" and "1s", each of 3 darks
    And the tool result "/cover" should be "reopened"
    And rp lists a train lease held by "night" on train "guide", claiming no mount, within 5 seconds
    And rp lists no train lease held by "guide-darks" within 5 seconds

  Scenario: A build under its caller's lease ends at the unsafe transition with rp's refusal, and the masters already sent are kept
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator, a safety monitor and guide-darks registered
    And the simulated camera is covered
    And the workflow "night" holds rp's train lease on train "guide"
    When a second MCP client starts "build_guide_darks" with {"train_id": "guide", "exposures": ["2s", "3s"], "frames": 3, "lease_id": "the held lease"} in the background
    And the guider's library holds a master of "200ms"
    And the safety monitor reports unsafe
    And the safety status reports overall "unsafe" within 30 seconds
    And the background build answers
    Then the error message should contain "is not held: ended at the unsafe transition"
    And the cover should be closed
    And the guider's library should hold the master of "200ms" alone
