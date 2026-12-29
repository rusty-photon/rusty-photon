@serial
Feature: A characterization under rp's train lease
  characterize_mode runs under one of rp's train leases on its train, from
  its first call to rp to the end of its cleanup, so that no other workflow
  captures through the camera, moves the filter wheel or opens the cover
  between two of its frames
  (docs/services/exposure-model.md § The train lease).

  A call that names a lease_id runs under its caller's lease, which stays the
  caller's. A call without one takes a lease of its own first, under the
  holder "exposure-model", claiming no mount, and releases it after the
  cleanup. The unsafe transition ends every lease, and the frames are taken
  whatever the conditions: a run of its own lease takes it again and goes on
  with the next binning, since the one it was in may have lost the train in
  between, and a run under its caller's ends with rp's refusal, its panel off.

  A scenario's tool arguments name the lease the scenario took for a caller
  as the string "the held lease".

  Background:
    Given a simulated camera behind a flat panel with these modes:
      | readout_mode         | gain | bias_adu | e_per_adu | read_noise_e | compresses_from_adu |
      | High Gain Mode 16BIT | 56   | 487.3    | 0.337     | 1.3          | -                   |

  Scenario: A run holds its train under a lease of exposure-model and gives it back
    Given rp is running with the simulated train and exposure-model registered as a tool provider
    When a second MCP client starts "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30} in the background
    Then rp lists a train lease held by "exposure-model" on train "main", claiming no mount, within 20 seconds
    When the background run answers
    Then the tool call should succeed
    And rp lists no train lease held by "exposure-model" within 10 seconds

  Scenario: A run whose train another workflow holds is refused naming that lease, and nothing moves
    Given the simulated cover starts open
    And rp is running with the simulated train and exposure-model registered as a tool provider
    And the workflow "guide-darks" holds rp's train lease on train "main"
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}
    Then the tool call should return an error
    And the error message should contain "is held by lease"
    And the error message should contain "(guide-darks)"
    And the simulated cover should be open
    And the simulated camera has exposed no frame

  Scenario: A run under its caller's lease leaves the lease the caller's
    Given rp is running with the simulated train and exposure-model registered as a tool provider
    And the workflow "commissioning" holds rp's train lease on train "main"
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "lease_id": "the held lease"}
    Then the tool call should succeed
    And the tool result "/measured" should have 1 entries
    And rp lists a train lease held by "commissioning" on train "main", claiming no mount, within 5 seconds
    And rp lists no train lease held by "exposure-model" within 5 seconds

  Scenario: A run of its own loses one binning to the unsafe transition, goes on and leaves the cover closed
    Given a simulated safety monitor that reports safe
    And the simulated camera bins up to 2
    And the simulated cover starts open
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When a second MCP client starts "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30} in the background
    And the simulated panel is lit
    And the simulated safety monitor reports unsafe
    And the background run answers
    Then the tool call should succeed
    And the tool result "/failed" should have 1 entries
    And the tool result "/failed/0/binning" should be "1x1"
    And the tool result "/failed/0/error" should mention "the train lease ended"
    And the tool result "/measured" should have 1 entries
    And the tool result "/measured/0/binning" should be "2x2"
    And the tool result "/cover_restored" should be false
    And the simulated cover should be closed
    And the simulated panel should be off

  Scenario: A run under its caller's lease ends at the unsafe transition with rp's refusal, its panel off
    Given a simulated safety monitor that reports safe
    And rp is running with the simulated train and exposure-model registered as a tool provider
    And the workflow "commissioning" holds rp's train lease on train "main"
    When a second MCP client starts "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "lease_id": "the held lease"} in the background
    And the simulated panel is lit
    And the simulated safety monitor reports unsafe
    And the background run answers
    Then the tool call should return an error
    And the error message should contain "is not held: ended at the unsafe transition"
    And the simulated panel should be off

  Scenario: A run whose train another workflow takes after the unsafe transition ends and leaves it alone
    Given a simulated safety monitor that reports safe
    And the simulated camera bins up to 2
    And the simulated cover starts open
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When a second MCP client starts "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "brightness": 5} in the background
    And the simulated camera is exposing a flat at a binning of 1
    And the simulated safety monitor reports unsafe
    And the workflow "calibrator-flats" takes rp's train lease on train "main" from the run
    And the background run answers
    Then the tool call should return an error
    And the error message should contain "is held by lease"
    And the error message should contain "(calibrator-flats)"
    And the simulated panel should still be lit
    And the simulated cover should be closed
    When the MCP client calls "get_camera_modes" with {}
    Then the tool result "/camera_modes" should have 0 entries

  Scenario: A run that loses rp to a restart puts the rig back once rp answers again
    Given the simulated cover starts open
    And the simulated camera starts in readout mode "High Gain Mode 16BIT" at gain 40 and offset 12
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When a second MCP client starts "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30} in the background
    And the simulated camera is exposing a flat at a binning of 1
    And rp is restarted after 3 seconds
    Then the simulated cover should be open within 60 seconds
    And the simulated panel should be off
    And the simulated camera should be in readout mode "High Gain Mode 16BIT" at gain 40 and offset 12
    And rp lists no train lease held by "exposure-model" within 10 seconds
