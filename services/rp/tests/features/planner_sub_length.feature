@serial
Feature: The planner chooses the sub length of a time goal
  A time goal asks for integration and leaves its subs to the planner
  (rp.md § The Sub Length). Each pass takes the shortest of the camera's
  dark exposures whose sky, by the published exposure model, swamps the
  read noise, and which does not clip the target. How far the sky swamps
  it is the swamp factor, the sky electrons of a sub over the read noise
  squared, and 10 is far enough. A pass keeps the sub of the newest frame
  tonight until its factor falls below 10 or a shorter sub reaches 12.

  Where nothing is published, or nothing says how bright the target is,
  the goal takes its `fallback_sub`. A fixed goal's frames always have the
  exposure it names.

  The scenarios ask in the moonless night of 2026-01-17 at latitude
  51.0786, longitude -0.2944. "Zenith Field", at RA 8 h, Dec +51, stands
  overhead at midnight, so the model predicts its dark level as it is
  published. The camera's read noise of 1.3 electrons and its usable well
  of 21900 are those of the published mode. On a sky of 0.2 electrons a
  second a sub of 1 minute has a factor of 7.1, one of 2 minutes 14.2 and
  one of 3 minutes 21.3.

  Scenario Outline: A pass takes the shortest sub whose sky swamps the read noise
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the target "zenith-field" has the published highlight 1.0 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | <sky>                |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}]
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-18T00:00:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure/duration_secs" should be the JSON <seconds>
    And the tool result at "/sub/chosen_by" should be the JSON "<chosen_by>"

    Examples:
      | sky   | seconds | chosen_by    |
      | 0.657 | 30.0    | swamp_target |
      | 0.2   | 120.0   | swamp_target |
      | 0.028 | 720.0   | swamp_target |
      | 0.010 | 720.0   | longest_sub  |

  Scenario Outline: A bright target caps the sub where it would clip
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the target "zenith-field" has the published highlight <peak> in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.028                |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}]
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-18T00:00:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure/duration_secs" should be the JSON <seconds>
    And the tool result at "/sub/chosen_by" should be the JSON "<chosen_by>"

    Examples:
      | peak   | seconds | chosen_by    |
      | 129.0  | 120.0   | usable_well  |
      | 1000.0 | 30.0    | shortest_sub |

  Scenario: The exposure of a fixed goal of the same frames is no sub of the time goal
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the target "zenith-field" has the published highlight 1.0 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.2                  |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}, {"filter": "Red", "binning": "1x1", "exposure_duration": "2m", "desired_count": 10}]
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-18T00:00:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure/duration_secs" should be the JSON 180.0

  Scenario Outline: The sub in use stays until its factor falls short or a shorter one reaches 12
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the target "zenith-field" has the published highlight 1.0 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.2                  |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}]
    And rp took these Red frames in the night of "2026-01-17":
      | target       | started              | exposure | sky_e_per_s | peak_e_per_s |
      | zenith-field | 2026-01-17T23:45:00Z | 8m       | 0.2         |              |
      | zenith-field | 2026-01-17T23:55:00Z | <newest> | <sky>       |              |
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-18T00:00:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure/duration_secs" should be the JSON <seconds>
    And the tool result at "/sub/chosen_by" should be the JSON "<chosen_by>"

    # 2 minutes have a factor of 7.8 at 0.11, 10.7 at 0.15 and 14.2 at 0.2.
    Examples:
      | newest | sky  | seconds | chosen_by    |
      | 2m     | 0.11 | 180.0   | swamp_target |
      | 2m     | 0.15 | 120.0   | swamp_target |
      | 3m     | 0.15 | 180.0   | current_sub  |
      | 3m     | 0.2  | 120.0   | swamp_target |

  Scenario: A frame rp has not measured yet is still the sub in use
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the target "zenith-field" has the published highlight 1.0 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.15                 |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}]
    And rp took these Red frames in the night of "2026-01-17":
      | target       | started              | exposure | sky_e_per_s | peak_e_per_s |
      | zenith-field | 2026-01-17T23:55:00Z | 3m       |             |              |
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-18T00:00:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure/duration_secs" should be the JSON 180.0
    And the tool result at "/sub/chosen_by" should be the JSON "current_sub"

  Scenario: A target of unknown brightness takes the fallback sub until a frame of it is measured
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.028                |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}]
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-17T23:30:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure/duration_secs" should be the JSON 300.0
    And the tool result at "/sub" should be the JSON {"chosen_by": "fallback_sub", "swamp_factor": null, "why": "5m is the goal's fallback_sub: nothing says how bright the target is until a frame of it is measured"}
    Given rp took these Red frames in the night of "2026-01-17":
      | target       | started              | exposure | sky_e_per_s | peak_e_per_s |
      | zenith-field | 2026-01-17T23:31:00Z | 5m       | 0.028       | 40           |
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-17T23:40:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure/duration_secs" should be the JSON 480.0
    And the tool result at "/sub/chosen_by" should be the JSON "usable_well"

  Scenario: A nebula too faint for a frame to show takes the sub its sky asks for
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.028                |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}]
    And rp took these Red frames in the night of "2026-01-17":
      | target       | started              | exposure | sky_e_per_s | peak_e_per_s |
      | zenith-field | 2026-01-17T23:31:00Z | 5m       | 0.028       | 0            |
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-17T23:40:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure/duration_secs" should be the JSON 720.0
    And the tool result at "/sub/chosen_by" should be the JSON "swamp_target"

  Scenario Outline: A target that clips the fallback sub takes shorter ones until it no longer clips
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.028                |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}]
    And rp took these Red frames in the night of "2026-01-17":
      | target       | started              | exposure | sky_e_per_s | peak_e_per_s |
      | zenith-field | 2026-01-17T23:31:00Z | 5m       | 0.028       | 129          |
      | zenith-field | 2026-01-17T23:40:00Z | <next>   | 0.028       | 129          |
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-18T00:00:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure/duration_secs" should be the JSON <seconds>
    And the tool result at "/sub/chosen_by" should be the JSON "usable_well"

    # The well fills in 170 s. A clipped sub says only that it was too long.
    Examples:
      | next | seconds |
      | 5m   | 180.0   |
      | 3m   | 120.0   |
      | 2m   | 120.0   |

  Scenario: A sub that clipped a sharp core stays out for the night
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.010                |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}]
    And rp took these Red frames in the night of "2026-01-17":
      | target       | started              | exposure | sky_e_per_s | peak_e_per_s        |
      | zenith-field | 2026-01-17T23:31:00Z | 5m       | 0.010       | 44 with a full core |
      | zenith-field | 2026-01-17T23:40:00Z | 3m       | 0.010       | 45                  |
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-18T00:00:00Z"
    Then the tool call should succeed
    # At 45 electrons a second 5 minutes fill 0.6 of the well.
    And the tool result at "/exposure/duration_secs" should be the JSON 180.0
    And the tool result at "/sub/chosen_by" should be the JSON "usable_well"

  Scenario: Only the ladder limits a target the catalogue has no size of, once a frame of it is measured
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.028                |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}]
    And rp took these Red frames in the night of "2026-01-17":
      | target       | started              | exposure | sky_e_per_s | peak_e_per_s |
      | zenith-field | 2026-01-17T23:31:00Z | 5m       | 0.028       |              |
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-17T23:40:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure/duration_secs" should be the JSON 720.0

  Scenario: With nothing published a time goal takes its fallback sub
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}]
    And rp took these Red frames in the night of "2026-01-17":
      | target       | started              | exposure | sky_e_per_s | peak_e_per_s |
      | zenith-field | 2026-01-17T23:31:00Z | 3m       | 0.2         | 1.0          |
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-18T00:00:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure" should be the JSON {"filter": "Red", "duration_secs": 300.0, "binning": "1x1"}
    And the tool result at "/sub/chosen_by" should be the JSON "fallback_sub"

  Scenario Outline: A camera or a filter the planner cannot choose for leaves the fallback sub
    Given rp is running with a rig whose described camera has darks of "<ladder>"
    And an MCP client connected to rp
    And the target "zenith-field" has the published highlight 1.0 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.2                  |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "<filter>", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}]
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-18T00:00:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure/duration_secs" should be the JSON 300.0
    And the tool result at "/sub/chosen_by" should be the JSON "fallback_sub"

    Examples:
      | ladder         | filter |
      |                | Red    |
      | 30s, 2m, 5m    | Ha     |

  Scenario: A fixed goal has the exposure it names, and no sub to explain
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the target "zenith-field" has the published highlight 1.0 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.2                  |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "exposure_duration": "8m", "desired_count": 10}]
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-18T00:00:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure/duration_secs" should be the JSON 480.0
    And the tool result should have no "sub"

  Scenario: The night names the subs a time goal would take
    Given rp is running with a rig whose described camera has darks of "30s, 1m, 2m, 3m, 5m, 8m, 12m"
    And an MCP client connected to rp
    And the target "zenith-field" has the published highlight 129.0 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.028                |
    And the MCP client has added a target named "Zenith Field" at ra_hours 8.0 dec_degrees 51.0
    And the MCP client has set the goals of "zenith-field" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "6h", "fallback_sub": "5m"}, {"filter": "Red", "binning": "1x1", "exposure_duration": "10s", "desired_count": 10}]
    When the MCP client calls "get_night" at time "2026-01-18T00:00:00Z"
    Then the tool call should succeed
    And the tool result at "/targets/0/goals/0/subs/0/sub" should be the JSON "2m"
    And the tool result at "/targets/0/goals/0/subs/0/chosen_by" should be the JSON "usable_well"
    And the first goal's subs span the first target's windows
    And the tool result at "/targets/0/goals/1" should be the JSON {"moon_held": []}
