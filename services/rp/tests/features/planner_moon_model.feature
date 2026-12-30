Feature: Planner Moon avoidance by the published sky model
  A filter's Moon entry can carry a budget beside its rule:
  `max_time_factor`, the most a goal may cost in integration time (rp.md
  § Moon Avoidance, The model form). Where the published exposure model
  knows the goal's camera mode, the filter's sky and a dark level for it,
  the planner works out how many times longer the goal's frame must
  integrate than it would with the Moon down, and allows the goal while
  that is within the budget. The rule then has no say. Every goal the
  model cannot judge is judged by its rule, as if it had no budget.

  Goals are ordered by one figure per filter: what the filter costs under
  a reference Moon, full and 60 degrees away. When a filter in play has no
  such figure, every goal is ordered by the separation its rule requires.

  The scenarios ask at the times of planner_moon_avoidance.feature, at the
  same site (latitude 51.0786, longitude -0.2944):

  - 2026-01-03T00:00:00Z, a nearly full Moon 66 degrees up at RA 6.483 h,
    Dec +27.83. "Near Field", at RA 6.483 h, Dec +77.83, stands 63 degrees
    up and 50 degrees from it, nearer than any rule below allows. "Far
    Field", at RA 18.483 h, Dec +60, stands 21 degrees up and 92 degrees
    from it, where the Red rule asks for 89.7.
  - 2026-03-20T22:00:00Z, the Moon below the horizon.

  With the sky published below, 300 s of Luminance cost about 16 times
  their integration at Near Field and Ha about 3.5 times; Red costs about
  13 times at Far Field on the typical dark level and 2.2 times on one ten
  times as bright. The reference costs are about 14 for Luminance and Red
  and 3.2 for Ha.

  Background:
    Given rp's planner holds goals to these Moon rules:
      | filter    | distance_degrees | width_days | max_time_factor |
      | (default) | 120              | 14         | 3               |
      | Red       | 90               | 10         | 3               |
      | Ha        | 60               | 7          | 5               |

  Scenario: A goal within its budget is taken nearer the full Moon than its rule allows
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter    | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Luminance | 0.018                | 0.65                 |
      | Ha        | 0.0001               | 0.017                |
    And the MCP client has added the always-visible target "Near Field" at ra_hours 6.483 dec_degrees 77.83 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 300s              | 10            |
      | Ha        | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "best_transiting_candidate"
    And the result filter should be "Ha"

  Scenario: A goal over its budget is held back where its rule would allow it
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.65                 |
    And the MCP client has added the always-visible target "Far Field" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "moon_avoidance"
    And the result target should be null

  Scenario: With nothing published the rules decide, whatever the budgets
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Near Field" at ra_hours 6.483 dec_degrees 77.83 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 300s              | 10            |
      | Ha        | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "moon_avoidance"
    Given the MCP client has added the always-visible target "Far Field" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "far-field"
    And the result filter should be "Red"

  Scenario: A goal in a camera mode the publication does not hold is judged by its rule
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.65                 |
    And the MCP client has added the always-visible target "Far Field" at ra_hours 18.483 dec_degrees 60.0
    When the MCP client sets the goals of "far-field" to the JSON [{"filter": "Red", "binning": "1x1", "readout_mode": "Another Mode", "exposure_duration": "5m", "desired_count": 10}]
    And the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "far-field"
    When the MCP client sets the goals of "far-field" to the JSON [{"filter": "Red", "binning": "1x1", "readout_mode": "High Gain", "exposure_duration": "5m", "desired_count": 10}]
    And the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "moon_avoidance"

  Scenario: A filter without a moonlight scale is judged by its rule while the Moon is up
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    |                      | 0.65                 |
    And the MCP client has added the always-visible target "Far Field" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "far-field"

  # The two targets share a position. "Bright Nebula" is ten times as bright
  # as the typical dark sky, so the same moonlight costs it less.
  Scenario: A target's own dark level decides what moonlight costs it
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the target "bright-nebula" has the published dark level 6.5 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.65                 |
    And the MCP client has added the always-visible target "Any Field" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    And the MCP client has added the always-visible target "Bright Nebula" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "bright-nebula"

  # These rules put Ha before Luminance, and the reference costs Luminance
  # before Ha, so the answer shows which of the two ordered the goals. Red
  # stands on a target of its own that never wins: it is not transiting.
  Scenario Outline: With the Moon down the goals go by reference cost when every filter in play has one, and by rule otherwise
    Given rp's planner holds goals to these Moon rules:
      | filter    | distance_degrees | width_days | max_time_factor |
      | Luminance | 60               | 7          | 3               |
      | Red       | 40               | 7          | 3               |
      | Ha        | 120              | 14         | 5               |
    And rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter    | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Luminance | 0.018                | 0.65                 |
      | Red       | <red_scale>          | 0.65                 |
      | Ha        | 0.0001               | 0.017                |
    And the MCP client has added the always-visible target "Two Filters" at ra_hours 9.88 dec_degrees 0.0 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Ha        | 1x1     | 300s              | 10            |
      | Luminance | 1x1     | 300s              | 10            |
    And the MCP client has added the always-visible target "Red Field" at ra_hours 3.0 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "two-filters"
    And the result filter should be "<first>"

    Examples:
      | red_scale | first     |
      | 0.018     | Luminance |
      |           | Ha        |

  Scenario: The night holds back the goals over their budget and not those within it
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter    | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Luminance | 0.018                | 0.65                 |
      | Ha        | 0.0001               | 0.017                |
    And the MCP client has added the always-visible target "Near Field" at ra_hours 6.483 dec_degrees 77.83 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 300s              | 10            |
      | Ha        | 1x1     | 300s              | 10            |
    When the MCP client calls "get_night" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And goal 1 of "near-field" is held by the Moon across its windows
    And goal 2 of "near-field" is not held by the Moon

  Scenario: On a rig of two cameras the call's train says whose publication judges the goals
    Given rp is running with a rig of two cameras, one of which an exposure model can describe
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.65                 |
    And the MCP client has added the always-visible target "Far Field" at ra_hours 18.483 dec_degrees 60.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "far-field"
    When the MCP client calls "get_next_target" with train "main" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "moon_avoidance"

  Scenario: A mosaic's goals are judged for the camera of its own train
    Given rp is running with a rig of two cameras, one of which an exposure model can describe
    And an MCP client connected to rp
    And the rig's camera has this published sky:
      | filter    | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Luminance | 0.018                | 0.65                 |
      | Ha        | 0.0001               | 0.017                |
    And the MCP client has added the target "Near Field" at ra_hours 6.483 dec_degrees 77.83 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    When the MCP client sets the goals of "near-field" to the JSON [{"filter": "Luminance", "binning": "1x1", "exposure_duration": "5m", "desired_count": 10}, {"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 10}]
    And the MCP client calls "get_next_target" with train "main" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result filter should be "Ha"
    When the MCP client calls "get_night" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And goal 1 of "near-field" is held by the Moon across its windows
    And goal 2 of "near-field" is not held by the Moon

  # The level is the one the target had before it became a mosaic, and it
  # would bring Red within its budget. The panels have none of their own.
  Scenario: A mosaic's night and its panels are judged on the typical dark level, whatever the target's own was
    Given rp is running with a rig whose camera an exposure model can describe
    And an MCP client connected to rp
    And the target "bright-nebula" has the published dark level 6.5 in "Red"
    And the rig's camera has this published sky:
      | filter | scale_e_per_s_per_nl | typical_rate_e_per_s |
      | Red    | 0.018                | 0.65                 |
    And the MCP client has added the target "Bright Nebula" at ra_hours 18.483 dec_degrees 60.0 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    When the MCP client sets the goals of "bright-nebula" to the JSON [{"filter": "Red", "binning": "1x1", "exposure_duration": "5m", "desired_count": 10}]
    And the MCP client calls "get_next_target" with train "main" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "moon_avoidance"
    When the MCP client calls "get_night" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And goal 1 of "bright-nebula" is held by the Moon across its windows
