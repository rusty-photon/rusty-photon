@serial
Feature: Goals name the camera settings their frames are taken at
  A goal may name the camera settings its frames are taken at:
  `readout_mode` (the name of one of the camera's `ReadoutModes`),
  `gain` and `offset`. Each is optional, and one the goal leaves unset is
  omitted from the goal object, in and out.

  The settings are part of the goal's identity. A setting the goal
  leaves unset matches every value, so two goals of a target overlap
  when some frame could count toward both: they share the filter, the
  binning and the exposure, and each setting is the same in both or
  unset in at least one. A goal set with an overlapping pair is refused.

  Progress takes a frame's settings from its name, so a goal naming a
  setting needs that setting's token — `{readout_mode}`, `{gain}`,
  `{offset}` — in `session.file_naming_pattern`, and is refused without
  it. A goal naming a setting counts only the frames whose name carries
  that value; a readout mode is carried in its filename form, its name
  with every character but a letter or digit removed
  (`High Gain Mode 16BIT` is `HighGainMode16BIT`). A frame whose setting
  was not known is named `NA` and counts toward no goal naming that
  setting.

  The planner's `exposure` carries the goal's binning and the settings
  it names, which is what `capture` needs to take its frames as the goal
  counts them.

  See docs/services/rp.md § Goal camera settings.

  Scenario: A goal naming a readout mode, a gain and an offset is stored and returned with them
    Given rp is running with a target store and the file naming pattern "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}_{gain}_{offset}"
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5, "readout_mode": "High Gain Mode 16BIT", "gain": 30, "offset": 30}, {"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20, "readout_mode": "PhotoGraphic DSO 16BIT"}]
    Then the tool call should succeed
    And the goals of "andromeda" should be the JSON [{"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5, "readout_mode": "High Gain Mode 16BIT", "gain": 30, "offset": 30}, {"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20, "readout_mode": "PhotoGraphic DSO 16BIT"}]

  Scenario: Two goals that could count the same frame are refused
    Given rp is running with a target store and the file naming pattern "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}_{gain}_{offset}"
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20}, {"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5, "readout_mode": "High Gain Mode 16BIT"}]
    Then the tool call should return an error
    And the error message should contain "overlapping goals"

  Scenario: A goal naming a setting the file naming pattern cannot carry is refused
    Given rp is running with a target store and the file naming pattern "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}"
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5, "gain": 30}]
    Then the tool call should return an error
    And the error message should contain "session.file_naming_pattern carries no {gain} token"

  Scenario: Progress counts a frame toward a goal only when its name carries the settings the goal names
    Given rp is running with a target store and the file naming pattern "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}_{gain}_{offset}"
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    And the MCP client has set the goals of "andromeda" to the JSON [{"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5, "readout_mode": "High Gain Mode 16BIT", "gain": 30}, {"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20, "readout_mode": "PhotoGraphic DSO 16BIT"}]
    And the data directory contains these frames:
      | path                                                                                  | sidecar    |
      | andromeda/2026-12-12/Light/andromeda_Ha_1x1_0001_5m_HighGainMode16BIT_30_30_aaaa0001.fits    | absent     |
      | andromeda/2026-12-12/Light/andromeda_Ha_1x1_0002_5m_HighGainMode16BIT_30_30_aaaa0002.fits    | absent     |
      | andromeda/2026-12-12/Light/andromeda_Ha_1x1_0001_5m_HighGainMode16BIT_0_30_aaaa0003.fits     | absent     |
      | andromeda/2026-12-12/Light/andromeda_Ha_1x1_0001_5m_PhotoGraphicDSO16BIT_30_30_aaaa0004.fits | absent     |
      | andromeda/2026-12-12/Light/andromeda_Ha_1x1_0002_5m_PhotoGraphicDSO16BIT_0_10_aaaa0005.fits  | absent     |
      | andromeda/2026-12-12/Light/andromeda_Ha_1x1_0001_5m_NA_30_30_aaaa0006.fits                   | absent     |
    When the MCP client calls "get_target" for slug "andromeda"
    Then the tool call should succeed
    And the progress of the target should be the JSON [{"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 5, "readout_mode": "High Gain Mode 16BIT", "gain": 30, "good": 2, "total": 2}, {"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20, "readout_mode": "PhotoGraphic DSO 16BIT", "good": 2, "total": 2}]

  Scenario: The planner's exposure carries the goal's binning and camera settings
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is configured with the file naming pattern "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}_{gain}_{offset}"
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Settings Field"
    And the MCP client has set the goals of "settings-field" to the JSON [{"filter": "Ha", "binning": "2x2", "exposure_duration": "5m", "desired_count": 5, "readout_mode": "High Gain Mode 16BIT", "gain": 30, "offset": 10}]
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure" should be the JSON {"filter": "Ha", "duration_secs": 300.0, "binning": "2x2", "readout_mode": "High Gain Mode 16BIT", "gain": 30, "offset": 10}
