@serial
Feature: rp keeps each camera's geometry in its configuration
  A train's field of view is its focal length with its camera's sensor
  size and pixel size, and the binnings a goal may take are its imaging
  cameras' largest. The targets inbox needs both while the cameras may be
  powered down, so each camera's geometry is configuration, six fields of
  its `equipment.cameras[]` entry: `sensor_width_px`, `sensor_height_px`,
  `pixel_size_x_um`, `pixel_size_y_um`, `max_bin_x` and `max_bin_y`. rp
  keeps them there itself, as it keeps the readout modes: each time a
  camera connects, a field the file lacks or holds otherwise is written
  from the camera, in one write with its readout modes.

  The geometry a camera has is its session's, fact by fact, else the
  configured one. `get_target_context` names the square binnings a goal
  may take, `1x1` up to the largest an imaging camera takes on both
  axes, and gives each train its sole rotator, its field of view and what
  one of its pixels sees. A goal
  whose binning is larger than every imaging camera takes, on either
  axis, is refused when it is written; while no imaging camera's
  geometry names its largest binning, any binning is accepted.

  See docs/services/rp.md § Recorded Camera Geometry.

  Scenario: rp writes the geometry a camera reports into its configuration file
    Given the simulated camera reports 160 by 120 pixels of 2.4 microns and bins up to 4
    When rp starts
    Then rp's configuration file gives the camera "sim-cam" 160 by 120 pixels of 2.4 microns and binning up to 4

  Scenario: get_target_context gives the field and binnings of a camera that has not connected
    Given rp is running with a target store and an unreachable imaging camera of 9576 by 6384 pixels of 3.76 microns binning up to 4, on a train of 530 mm
    When the MCP client calls "get_target_context"
    Then the tool call should succeed
    And the target context names the binnings "1x1, 2x2, 3x3, 4x4"
    And the target context gives the train "main" a field of view of 3.8924 by 2.5949 degrees
    And the target context gives the train "main" pixels of 1.4633 arcseconds
    And the target context gives the train "main" no rotator

  Scenario: Without a camera's geometry the train has no field of view and no binnings are named
    Given rp is running with a target store and an unreachable imaging camera configured with the readout modes "Normal"
    When the MCP client calls "get_target_context"
    Then the tool call should succeed
    And the target context names no binnings
    And the target context gives the train "main" no field of view
    And the target context gives the train "main" no pixel scale

  Scenario: A goal binning larger than every imaging camera takes is refused
    Given rp is running with a target store and an unreachable imaging camera of 9576 by 6384 pixels of 3.76 microns binning up to 4, on a train of 530 mm
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Ha", "binning": "6x6", "exposure_duration": "5m", "desired_count": 5}]
    Then the tool call should return an error
    And the error message should contain "binning 6x6 is larger than the imaging cameras take (up to 4x4)"

  Scenario: A goal binning an imaging camera takes is stored
    Given rp is running with a target store and an unreachable imaging camera of 9576 by 6384 pixels of 3.76 microns binning up to 4, on a train of 530 mm
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Ha", "binning": "2x2", "exposure_duration": "5m", "desired_count": 5}]
    Then the tool call should succeed
    And the goals of "andromeda" should be the JSON [{"filter": "Ha", "binning": "2x2", "exposure_duration": "5m", "desired_count": 5}]

  Scenario: Any binning is accepted while no imaging camera's largest binning is known
    Given rp is running with a target store and an unreachable imaging camera configured with the readout modes "Normal"
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Ha", "binning": "8x8", "exposure_duration": "5m", "desired_count": 5}]
    Then the tool call should succeed
