@serial @wip
Feature: rp holds what the provider measured
  After a run that measured anything, the provider publishes its camera table
  to rp, which stores it and reads it without the provider
  (docs/services/exposure-model.md § Publication). An entry belongs to the
  camera that reports its unique id and driver version. Once the camera
  reports another, rp treats the entry as not published, and a new run is
  what makes one that applies.

  Background:
    Given a simulated camera behind a flat panel with these modes:
      | readout_mode         | gain | bias_adu | e_per_adu | read_noise_e | compresses_from_adu |
      | High Gain Mode 16BIT | 56   | 487.3    | 0.337     | 1.3          | -                   |
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}
    Then the tool call should succeed

  Scenario: The measured mode applies to the camera, in rp and after rp's restart
    When the MCP client calls "get_exposure_model" with {}
    Then the tool result "/published" should be true
    And the tool result "/camera_modes" should have 1 entries
    And the tool result "/camera_modes/0/camera_id" should be "main-cam"
    And the tool result "/camera_modes/0/applies" should be true
    When rp is restarted
    And the MCP client calls "get_exposure_model" with {}
    Then the tool result "/camera_modes" should have 1 entries
    And the tool result "/camera_modes/0/applies" should be true

  Scenario: A mode measured with another driver version does not apply until it is measured again
    When the simulated camera's driver version becomes "2.0.0"
    And rp is restarted
    And the MCP client calls "get_exposure_model" with {}
    Then the tool result "/camera_modes/0/applies" should be false
    And the tool result "/camera_modes/0/reason" should mention "2.0.0"
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}
    And the MCP client calls "get_exposure_model" with {}
    Then the tool result "/camera_modes" should have 1 entries
    And the tool result "/camera_modes/0/applies" should be true
