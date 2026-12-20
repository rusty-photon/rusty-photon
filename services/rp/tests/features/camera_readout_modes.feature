@serial
Feature: rp keeps each camera's readout modes in its configuration
  A goal names the readout mode its frames are taken in, and rp refuses
  a goal whose mode none of the imaging trains' cameras lists, when the
  goal is written. The cameras may be powered down when that happens,
  so each camera's list is configuration,
  `equipment.cameras[].readout_modes`, and rp keeps it there itself:
  each time a camera connects, rp compares the `ReadoutModes` it reads
  with the list in its configuration file, and when the file's list is
  absent or differs, the camera wins and rp writes the camera's list
  into the file.

  The list a camera has is the one its session read when it connected;
  while it has not connected, it is the configured one.
  `get_target_context` names every mode the imaging trains' cameras
  list, once each, and the goal rules check a goal's `readout_mode`
  against the same list, exactly as `capture` compares it. While no
  imaging camera has a list, any mode is accepted.

  See docs/services/rp.md § Camera Readout Modes.

  Scenario: rp writes the readout modes a camera lists into its configuration file
    Given the simulated camera lists the readout modes "Normal" and "High Gain"
    When rp starts
    Then rp's configuration file gives the camera "sim-cam" the readout modes "Normal, High Gain"

  Scenario: A camera's own readout modes replace configured ones it does not list
    Given the simulated camera lists the readout modes "Normal" and "High Gain"
    And rp's configuration gives the camera "sim-cam" the readout modes "Old Mode"
    And the camera "sim-cam" is the camera of imaging train "main"
    When rp starts
    Then rp's configuration file gives the camera "sim-cam" the readout modes "Normal, High Gain"
    When the MCP client calls "get_target_context"
    Then the tool call should succeed
    And the target context names the readout modes "Normal, High Gain"

  Scenario: get_target_context names the configured readout modes of a camera that has not connected
    Given rp is configured with the file naming pattern "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}"
    And rp is running with a target store and an unreachable imaging camera configured with the readout modes "Normal, High Gain"
    When the MCP client calls "get_target_context"
    Then the tool call should succeed
    And the target context names the readout modes "Normal, High Gain"

  Scenario: A goal naming a readout mode no imaging camera lists is refused
    Given rp is configured with the file naming pattern "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}"
    And rp is running with a target store and an unreachable imaging camera configured with the readout modes "Normal, High Gain"
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5, "readout_mode": "High gain"}]
    Then the tool call should return an error
    And the error message should contain "is not one of the imaging cameras' readout modes (Normal, High Gain)"

  Scenario: A goal naming a readout mode an imaging camera lists is stored
    Given rp is configured with the file naming pattern "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}"
    And rp is running with a target store and an unreachable imaging camera configured with the readout modes "Normal, High Gain"
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5, "readout_mode": "High Gain"}]
    Then the tool call should succeed
    And the goals of "andromeda" should be the JSON [{"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5, "readout_mode": "High Gain"}]
