Feature: Planner haze hold from tonight's frames
  Thin haze lit by the Moon brightens the sky over what the published sky
  model says of clear air. The newest measured light frame of a goal
  tonight says by how much, and the planner scales the model's sky by that
  ratio (rp.md § Moon Avoidance, Tonight's sky). A goal the prediction
  leaves within its budget is held for haze when the corrected sky costs
  more than the budget. The hold ends a set time after the frame, since a
  held goal takes no frame that could measure the sky again.

  The scenarios ask in the night of 2026-01-02 at latitude 51.0786,
  longitude -0.2944, under a nearly full Moon. "Bright Nebula", at RA
  18.483 h, Dec +60, stands 21 degrees up and 92 degrees from the Moon. On
  the dark level 6.5 published below, 300 s of Red cost about 2.2 times
  their integration there, within the budget of 3, and the model predicts
  a sky of about 24 electrons a second. Twice that costs about 4.4 times.

  Background:
    Given rp's planner holds goals to these Moon rules:
      | filter    | distance_degrees | width_days | max_time_factor |
      | (default) | 120              | 14         | 3               |
      | Red       | 90               | 10         | 3               |

  Scenario Outline: A goal is held when its newest frame measured a sky beyond its budget
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the target "bright-nebula" has the published dark level 6.5 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.65                 |
    And the MCP client has added the always-visible target "Bright Nebula" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    And rp took these 300 s Red frames in the night of "2026-01-02":
      | target        | started              | sky_e_per_s |
      | bright-nebula | 2026-01-02T23:35:00Z | <earlier>   |
      | bright-nebula | 2026-01-02T23:45:00Z | <newest>    |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "<reason>"

    Examples:
      | earlier | newest | reason                    |
      | 24      | 24     | best_transiting_candidate |
      | 24      | 47     | haze_hold                 |
      | 47      | 24     | best_transiting_candidate |

  Scenario: A hold ends half an hour after the frame it comes from
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the target "bright-nebula" has the published dark level 6.5 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.65                 |
    And the MCP client has added the always-visible target "Bright Nebula" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    And rp took these 300 s Red frames in the night of "2026-01-02":
      | target        | started              | sky_e_per_s |
      | bright-nebula | 2026-01-02T23:45:00Z | 47          |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:19:00Z"
    Then the tool call should succeed
    And the result reason should be "haze_hold"
    And the result target should be null
    When the MCP client calls "get_next_target" at time "2026-01-03T00:21:00Z"
    Then the tool call should succeed
    And the recommended target should be "bright-nebula"

  Scenario: Haze over one target leaves the others on the clear-air sky
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the target "bright-nebula" has the published dark level 6.5 in "Red"
    And the target "other-nebula" has the published dark level 6.5 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.65                 |
    And the MCP client has added the always-visible target "Bright Nebula" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    And the MCP client has added the always-visible target "Other Nebula" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    And rp took these 300 s Red frames in the night of "2026-01-02":
      | target        | started              | sky_e_per_s |
      | bright-nebula | 2026-01-02T23:45:00Z | 47          |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "other-nebula"

  # The typical level is as high here as the nebula's own above, so the
  # prediction is the same and only what it rests on differs.
  Scenario: A target without a dark level of its own is not held for being bright
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 6.5                  |
    And the MCP client has added the always-visible target "Bright Nebula" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    And rp took these 300 s Red frames in the night of "2026-01-02":
      | target        | started              | sky_e_per_s |
      | bright-nebula | 2026-01-02T23:45:00Z | 47          |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "bright-nebula"

  Scenario: Without budgets a hazy frame changes nothing
    Given rp's planner holds goals to these Moon rules:
      | filter | distance_degrees | width_days |
      | Red    | 90               | 10         |
    And rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the target "bright-nebula" has the published dark level 6.5 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.65                 |
    And the MCP client has added the always-visible target "Bright Nebula" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    And rp took these 300 s Red frames in the night of "2026-01-02":
      | target        | started              | sky_e_per_s |
      | bright-nebula | 2026-01-02T23:45:00Z | 47          |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "bright-nebula"

  Scenario: Budgets with nothing published leave a hazy frame to the rules
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Bright Nebula" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    And rp took these 300 s Red frames in the night of "2026-01-02":
      | target        | started              | sky_e_per_s |
      | bright-nebula | 2026-01-02T23:45:00Z | 47          |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "bright-nebula"

  Scenario: A haze hold of no length holds nothing
    Given rp's planner has a haze hold of "0s"
    And rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the target "bright-nebula" has the published dark level 6.5 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.65                 |
    And the MCP client has added the always-visible target "Bright Nebula" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    And rp took these 300 s Red frames in the night of "2026-01-02":
      | target        | started              | sky_e_per_s |
      | bright-nebula | 2026-01-02T23:45:00Z | 47          |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "bright-nebula"

  Scenario: A hold outlives a restart of rp
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the target "bright-nebula" has the published dark level 6.5 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.65                 |
    And the MCP client has added the always-visible target "Bright Nebula" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    And rp took these 300 s Red frames in the night of "2026-01-02":
      | target        | started              | sky_e_per_s |
      | bright-nebula | 2026-01-02T23:45:00Z | 47          |
    When rp is restarted over the same rig
    And the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "haze_hold"

  Scenario: A mosaic is held for the haze its panel's frame measured
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the target "bright-nebula--p1" has the published dark level 6.5 in "Red"
    And the target "bright-nebula--p2" has the published dark level 6.5 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.65                 |
    And the MCP client has added the target "Bright Nebula" at ra_hours 18.483 dec_degrees 60.0 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    When the MCP client sets the goals of "bright-nebula" to the JSON [{"filter": "Red", "binning": "1x1", "exposure_duration": "5m", "desired_count": 10}]
    And the MCP client calls "get_next_target" with train "main" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "bright-nebula--p1"
    Given rp took these 300 s Red frames in the night of "2026-01-02":
      | target            | started              | sky_e_per_s |
      | bright-nebula--p1 | 2026-01-02T23:45:00Z | 60          |
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "haze_hold"
