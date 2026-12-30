@serial
Feature: Characterizing a camera mode
  characterize_mode measures one readout mode, gain and offset of a train's
  camera, at every symmetric binning the camera offers or only at the ones
  the call names: the bias level, the conversion gain, the read noise and the
  usable well, each per output pixel at the binning
  (docs/services/exposure-model.md).

  It closes the train's cover, takes pairs of bias frames with the panel off
  and pairs of flats by the panel's light up to past saturation, all through
  rp's tools, and computes the figures from the frames' pixels. The usable
  well ends where the response leaves its line, which for a mode that
  compresses lies below the camera's full range. Whatever way the run ends,
  the panel goes off, a cover that was open is reopened, and the camera
  returns to the readout mode, gain and offset it was at.

  A request the checks refuse moves nothing. A binning the camera refuses
  fails alone. The camera and its panel are simulated here with figures known
  in advance: at a binning of N the simulated camera adds the light of N x N
  pixels into one, so its read noise in electrons is N times a single
  pixel's, and its range in ADU stays the same.

  Background:
    Given a simulated camera behind a flat panel with these modes:
      | readout_mode         | gain | bias_adu | e_per_adu | read_noise_e | compresses_from_adu |
      | High Gain Mode 16BIT | 56   | 487.3    | 0.337     | 1.3          | -                   |
      | Extend Fullwell 2CMS | 0    | 490.1    | 1.296     | 5.4          | 45000               |

  Scenario: The provider's tools are in rp's catalog, ungated
    Given rp is running with the simulated train and exposure-model registered as a tool provider
    When the MCP client lists available tools
    Then the tool list should include "characterize_mode"
    And the tool list should include "get_camera_modes"
    And the safety status should list none of the provider's tools as gated

  Scenario: A mode that is linear to the end of its range has a usable well up to it
    Given the simulated camera bins up to 2
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}
    Then the tool call should succeed
    And the tool result "/measured" should have 2 entries
    And the tool result "/failed" should have 0 entries
    And the tool result "/published" should be true
    And the measured mode at binning "1x1" should have these figures:
      | figure                    | value | within_percent |
      | bias_adu                  | 487.3 | 1              |
      | conversion_gain_e_per_adu | 0.337 | 5              |
      | read_noise_e              | 1.3   | 6              |
      | usable_well_e             | 21900 | 6              |
    And the measured mode at binning "2x2" should have these figures:
      | figure                    | value | within_percent |
      | bias_adu                  | 487.3 | 1              |
      | conversion_gain_e_per_adu | 0.337 | 5              |
      | read_noise_e              | 2.6   | 6              |
      | usable_well_e             | 21900 | 6              |

  Scenario: A run that names its binnings measures only those
    Given the simulated camera bins up to 2
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "binnings": ["1x1"]}
    Then the tool call should succeed
    And the tool result "/measured" should have 1 entries
    And the tool result "/measured/0/binning" should be "1x1"
    And the tool result "/failed" should have 0 entries

  Scenario: A mode that compresses has a usable well up to where it leaves its line
    Given rp is running with the simulated train and exposure-model registered as a tool provider
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "Extend Fullwell 2CMS", "gain": 0, "offset": 30}
    Then the tool call should succeed
    And the measured mode at binning "1x1" should have these figures:
      | figure                    | value | within_percent |
      | bias_adu                  | 490.1 | 1              |
      | conversion_gain_e_per_adu | 1.296 | 5              |
      | read_noise_e              | 5.4   | 6              |
      | saturation_adu            | 45000 | 6              |
      | usable_well_e             | 57700 | 8              |

  Scenario: The cover, the panel and the camera's settings are put back
    Given the simulated cover starts open
    And the simulated camera starts in readout mode "Extend Fullwell 2CMS" at gain 0 and offset 12
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}
    Then the tool call should succeed
    And the tool result "/cover_restored" should be true
    And the tool result "/warnings" should have 0 entries
    And the simulated cover should be open
    And the simulated panel should be off
    And the simulated camera should be in readout mode "Extend Fullwell 2CMS" at gain 0 and offset 12
    And no frame was exposed while the simulated cover was open

  Scenario: A cover that started closed stays closed
    Given rp is running with the simulated train and exposure-model registered as a tool provider
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}
    Then the tool call should succeed
    And the tool result "/cover_restored" should be false
    And the simulated cover should be closed
    And the simulated panel should be off

  Scenario Outline: A request the camera cannot take is refused before anything moves
    Given the simulated cover starts open
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When the MCP client calls "characterize_mode" with <arguments>
    Then the tool call should return an error
    And the error message should contain "<reason>"
    And the simulated cover should be open
    And the simulated camera has exposed no frame

    Examples:
      | arguments                                                                                         | reason                                                |
      | {"train_id": "attic", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}           | train not found: attic                                |
      | {"train_id": "main", "gain": 56, "offset": 30}                                                    | name the readout mode to characterize                 |
      | {"train_id": "main", "readout_mode": "High Gain", "gain": 56, "offset": 30}                       | 'High Gain' is not one of camera 'main-cam''s readout |
      | {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "offset": 30}                        | has a Gain; name the gain to characterize             |
      | {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56}                          | has an Offset; name the offset to characterize        |

  Scenario Outline: A list of binnings the run cannot measure is refused before anything moves
    Given the simulated camera bins up to 2
    And the simulated cover starts open
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "binnings": <binnings>}
    Then the tool call should return an error
    And the error message should contain "<reason>"
    And the simulated cover should be open
    And the simulated camera has exposed no frame

    Examples:
      | binnings       | reason                                                                       |
      | []             | binnings names none                                                          |
      | ["1x1", "3x3"] | camera 'main-cam' offers no binning of 3x3; its largest symmetric one is 2x2 |

  Scenario: A camera with a colour sensor is refused before anything moves
    Given the simulated camera has a colour sensor
    And the simulated cover starts open
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}
    Then the tool call should return an error
    And the error message should contain "has a colour sensor (RGGB)"
    And the simulated cover should be open
    And the simulated camera has exposed no frame

  Scenario: A binning the camera refuses fails alone
    Given the simulated camera bins up to 2
    And the simulated camera refuses a binning of 2
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}
    Then the tool call should succeed
    And the tool result "/measured" should have 1 entries
    And the tool result "/failed" should have 1 entries
    And the tool result "/failed/0/binning" should be "2x2"
    And the tool result "/published" should be true

  Scenario: A cancelled run puts the rig back and keeps the binning it had measured
    Given the simulated camera bins up to 2
    And the simulated cover starts open
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When a second MCP client starts "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30} in the background
    And the simulated camera is exposing a flat at a binning of 2
    And the second MCP client disconnects
    Then the simulated cover should be open within 20 seconds
    And the simulated panel should be off
    When the MCP client calls "get_camera_modes" with {}
    Then the tool call should succeed
    And the tool result "/camera_modes" should have 1 entries
    And the tool result "/camera_modes/0/binning" should be "1x1"

  Scenario: Stopping the service ends the run and puts the rig back
    Given the simulated camera bins up to 2
    And the simulated cover starts open
    And the simulated camera starts in readout mode "Extend Fullwell 2CMS" at gain 0 and offset 12
    And rp is running with the simulated train and exposure-model registered as a tool provider
    When a second MCP client starts "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "brightness": 5} in the background
    And the simulated camera is exposing a flat at a binning of 1
    And exposure-model is stopped
    Then the simulated panel should be off
    And the simulated cover should be open
    And the simulated camera should be in readout mode "Extend Fullwell 2CMS" at gain 0 and offset 12
    When the background run answers
    Then the tool call should return an error
    And the error message should contain "cancelled: "

  Scenario: The newest measurement of a setting is current and the older ones are kept
    Given rp is running with the simulated train and exposure-model registered as a tool provider
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}
    Then the tool call should succeed
    When the MCP client calls "characterize_mode" with {"train_id": "main", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}
    Then the tool call should succeed
    When the MCP client calls "get_camera_modes" with {"camera_id": "main-cam"}
    Then the tool result "/camera_modes" should have 1 entries
    When the MCP client calls "get_camera_modes" with {"history": true}
    Then the tool result "/camera_modes" should have 2 entries
    When the MCP client calls "get_camera_modes" with {"camera_id": "guide-cam"}
    Then the tool result "/camera_modes" should have 0 entries
