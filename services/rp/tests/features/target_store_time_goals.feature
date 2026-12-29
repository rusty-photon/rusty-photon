@serial
Feature: A goal asks for an integration or for frames of one exposure
  A goal takes one of two forms. A time goal names an `integration`, the
  exposure to gather through its filter whatever the length of the subs,
  and a `fallback_sub`, the sub length the planner takes for it while it
  knows no better one. A fixed goal names an `exposure_duration` and a
  `desired_count`. A goal carries the two fields of its form and neither
  of the other's, and reads back as it was written.

  A time goal's progress is the summed exposure of the good frames it
  counts: every frame of its filter, binning and camera settings,
  whatever the frame's exposure, but the ones a fixed goal of the target
  counts, which are that goal's alone. It is met when that reaches the
  integration asked.

  Two time goals that could count the same frame are refused, as two
  fixed goals are. A time goal and a fixed goal of the same frames stand
  together, unless the time goal's `fallback_sub` is the fixed goal's
  exposure: its own subs would then count for the other goal and never
  for it.

  A camera's `dark_exposures` lists the sub lengths its dark library
  covers. A `fallback_sub` that no imaging camera lists is refused, once
  every imaging camera has a list; while one has none, any length is
  accepted, since the goal may be taken through that camera.

  See docs/services/rp.md § Goal forms and § Dark exposures.

  Scenario: Both forms of a goal are stored and returned as written
    Given rp is running with a target store, frame naming and a mosaic rig
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Luminance", "binning": "1x1", "integration": "6h 51m", "fallback_sub": "2m"}, {"filter": "Red", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20}]
    Then the tool call should succeed
    And the goals of "andromeda" should be the JSON [{"filter": "Luminance", "binning": "1x1", "integration": "6h 51m", "fallback_sub": "2m"}, {"filter": "Red", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20}]

  Scenario Outline: A goal that <case> is refused at the field at fault
    Given rp is running with a target store, frame naming and a mosaic rig
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [<goal>]
    Then the tool call should return an error
    And the error message should contain "goals[0].<field>"

    Examples:
      | case                              | goal                                                                                                         | field             |
      | names a count beside its time     | {"filter": "Red", "binning": "1x1", "integration": "2h", "fallback_sub": "2m", "desired_count": 5}           | desired_count     |
      | names an exposure beside its time | {"filter": "Red", "binning": "1x1", "integration": "2h", "fallback_sub": "2m", "exposure_duration": "5m"}    | exposure_duration |
      | names no fallback sub             | {"filter": "Red", "binning": "1x1", "integration": "2h"}                                                     | fallback_sub      |
      | names no integration              | {"filter": "Red", "binning": "1x1", "fallback_sub": "2m"}                                                    | integration       |
      | names no count                    | {"filter": "Red", "binning": "1x1", "exposure_duration": "5m"}                                               | desired_count     |
      | asks for nothing                  | {"filter": "Red", "binning": "1x1"}                                                                          | integration       |
      | asks for no time                  | {"filter": "Red", "binning": "1x1", "integration": "0s", "fallback_sub": "2m"}                               | integration       |
      | has a fallback sub of no length   | {"filter": "Red", "binning": "1x1", "integration": "2h", "fallback_sub": "0s"}                               | fallback_sub      |
      | has an integration that is no time | {"filter": "Red", "binning": "1x1", "integration": "two hours", "fallback_sub": "2m"}                       | integration       |

  Scenario: Two time goals that could count the same frame are refused whatever their fallback subs
    Given rp is running with a target store, frame naming and a mosaic rig
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "2h", "fallback_sub": "2m"}, {"filter": "Red", "binning": "1x1", "integration": "1h", "fallback_sub": "5m"}]
    Then the tool call should return an error
    And the error message should contain "overlapping goals"

  Scenario: A time goal whose fallback sub is a fixed goal's exposure is refused
    Given rp is running with a target store, frame naming and a mosaic rig
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "2h", "fallback_sub": "2m"}, {"filter": "Red", "binning": "1x1", "exposure_duration": "2m", "desired_count": 20}]
    Then the tool call should return an error
    And the error message should contain "overlapping goals"

  Scenario: A time goal counts frames of every exposure but the ones a fixed goal counts
    Given rp is running with a target store, frame naming and a mosaic rig
    And an MCP client connected to rp
    And the MCP client has added a target named "M31" at ra_hours 0.712 dec_degrees 41.269
    And the MCP client has set the goals of "m31" to the JSON [{"filter": "Luminance", "binning": "1x1", "integration": "2h", "fallback_sub": "2m"}, {"filter": "Luminance", "binning": "1x1", "exposure_duration": "10s", "desired_count": 40}]
    And the data directory contains these frames:
      | path                                                                      | sidecar |
      | m31/2026-07-29/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits  | absent  |
      | m31/2026-07-30/Light/m31_Luminance_1x1_0002_2m_fpos_1_-10C_aaaaaaa2.fits  | absent  |
      | m31/2026-07-30/Light/m31_Luminance_1x1_0003_2m_fpos_1_-10C_aaaaaaa3.fits  | absent  |
      | m31/2026-07-30/Light/m31_Luminance_1x1_0001_10s_fpos_1_-10C_bbbbbbb1.fits | absent  |
      | m31/2026-07-30/Light/m31_Luminance_2x2_0001_2m_fpos_1_-10C_ccccccc1.fits  | absent  |
      | m31/2026-07-30/Light/m31_Red_1x1_0001_2m_fpos_2_-10C_ddddddd1.fits        | absent  |
    When the MCP client calls "get_target" for slug "m31"
    Then the tool call should succeed
    And the progress of the target should be the JSON [{"filter": "Luminance", "binning": "1x1", "integration": "2h", "fallback_sub": "2m", "good": 3, "total": 3, "good_integration": "9m", "total_integration": "9m"}, {"filter": "Luminance", "binning": "1x1", "exposure_duration": "10s", "desired_count": 40, "good": 1, "total": 1}]

  Scenario: A rejected frame counts toward a time goal's total and not its good integration
    Given rp is running with a target store, frame naming and a mosaic rig
    And an MCP client connected to rp
    And the MCP client has added a target named "M31" at ra_hours 0.712 dec_degrees 41.269
    And the MCP client has set the goals of "m31" to the JSON [{"filter": "Luminance", "binning": "1x1", "integration": "2h", "fallback_sub": "2m"}]
    And the MCP client has set its grading max_hfr_pixels to 3.0
    And the data directory contains these frames:
      | path                                                                     | sidecar      |
      | m31/2026-07-30/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits | {"hfr": 2.0} |
      | m31/2026-07-30/Light/m31_Luminance_1x1_0002_2m_fpos_1_-10C_aaaaaaa2.fits | {"hfr": 9.0} |
    When the MCP client calls "get_target" for slug "m31"
    Then the tool call should succeed
    And the progress of the target should be the JSON [{"filter": "Luminance", "binning": "1x1", "integration": "2h", "fallback_sub": "2m", "good": 1, "total": 2, "good_integration": "5m", "total_integration": "7m"}]

  Scenario: The planner takes a time goal at its fallback sub until its integration is met
    Given rp is running with a target store, frame naming and a mosaic rig
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Long Field"
    And the MCP client has set the goals of "long-field" to the JSON [{"filter": "Luminance", "binning": "1x1", "integration": "10m", "fallback_sub": "2m"}, {"filter": "Red", "binning": "1x1", "exposure_duration": "3m", "desired_count": 1}]
    And the data directory contains these frames:
      | path                                                                                   | sidecar |
      | long-field/2026-03-18/Light/long-field_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits | absent  |
      | long-field/2026-03-18/Light/long-field_Luminance_1x1_0002_4m_fpos_1_-10C_aaaaaaa2.fits | absent  |
    When the MCP client calls "get_next_target" with train "main" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure" should be the JSON {"filter": "Luminance", "duration_secs": 120.0, "binning": "1x1"}
    Given the data directory contains these frames:
      | path                                                                                   | sidecar |
      | long-field/2026-03-20/Light/long-field_Luminance_1x1_0003_2m_fpos_1_-10C_aaaaaaa3.fits | absent  |
    When the MCP client calls "get_next_target" with train "main" at time "2026-03-20T22:05:00Z"
    Then the tool call should succeed
    And the tool result at "/exposure" should be the JSON {"filter": "Red", "duration_secs": 180.0, "binning": "1x1"}
    Given the data directory contains these frames:
      | path                                                                             | sidecar |
      | long-field/2026-03-20/Light/long-field_Red_1x1_0001_3m_fpos_2_-10C_bbbbbbb1.fits | absent  |
    When the MCP client calls "get_next_target" with train "main" at time "2026-03-20T22:10:00Z"
    Then the tool call should succeed
    And the result reason should be "end_of_session"

  Scenario: Each panel of a mosaic is to take a time goal's whole integration
    Given rp is running with a target store, frame naming and a mosaic rig
    And an MCP client connected to rp
    And the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    And the MCP client has set the goals of "m31" to the JSON [{"filter": "Luminance", "binning": "1x1", "integration": "10m", "fallback_sub": "2m"}]
    And the data directory contains these frames:
      | path                                                                             | sidecar |
      | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_8m_fpos_1_-10C_aaaaaaa1.fits | absent  |
      | m31--p1/2026-12-20/Light/m31--p1_Luminance_1x1_0002_5m_fpos_1_-10C_aaaaaaa2.fits | absent  |
      | m31--p2/2026-12-20/Light/m31--p2_Luminance_1x1_0001_2m_fpos_1_-10C_aaaaaaa3.fits | absent  |
    When the MCP client calls "get_target" for slug "m31"
    Then the tool call should succeed
    And the progress of the target should be the JSON [{"filter": "Luminance", "binning": "1x1", "integration": "20m", "fallback_sub": "2m", "good": 3, "total": 3, "good_integration": "12m", "total_integration": "15m"}]
    And the tool result at "/panels/0/progress" should be the JSON [{"filter": "Luminance", "binning": "1x1", "integration": "10m", "fallback_sub": "2m", "good": 2, "total": 2, "good_integration": "13m", "total_integration": "13m"}]

  Scenario: get_target_context names the sub lengths the imaging cameras have darks for
    Given rp is running with a target store and imaging cameras whose dark exposures are "5m, 1m, 2m" and "30s, 2m"
    When the MCP client calls "get_target_context"
    Then the tool call should succeed
    And the tool result at "/dark_exposures" should be the JSON ["30s", "1m", "2m", "5m"]
    And the tool result at "/trains/0/dark_exposures" should be the JSON ["1m", "2m", "5m"]
    And the tool result at "/trains/1/dark_exposures" should be the JSON ["30s", "2m"]

  Scenario: A fallback sub no imaging camera has a dark for is refused
    Given rp is running with a target store and imaging cameras whose dark exposures are "1m, 2m, 5m" and "30s, 2m"
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "2h", "fallback_sub": "3m"}]
    Then the tool call should return an error
    And the error message should contain "goals[0].fallback_sub"
    And the error message should contain "30s, 1m, 2m, 5m"
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "2h", "fallback_sub": "30s"}]
    Then the tool call should succeed

  Scenario: A fixed goal's exposure is held to no dark exposure
    Given rp is running with a target store and imaging cameras whose dark exposures are "1m, 2m" and "2m"
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Red", "binning": "1x1", "exposure_duration": "7s", "desired_count": 40}]
    Then the tool call should succeed

  Scenario: Any fallback sub is accepted while an imaging camera lists no dark exposures
    Given rp is running with a target store and imaging cameras whose dark exposures are "1m, 2m" and ""
    And an MCP client connected to rp
    And the MCP client has added a target named "Andromeda" at ra_hours 0.7123 dec_degrees 41.2688
    When the MCP client sets the goals of "andromeda" to the JSON [{"filter": "Red", "binning": "1x1", "integration": "2h", "fallback_sub": "3m"}]
    Then the tool call should succeed

  Scenario: validate_plan holds a time goal to the rules set_goals applies
    Given rp is running with a target store and imaging cameras whose dark exposures are "1m, 2m" and "2m"
    And an MCP client connected to rp
    When the MCP client validates entity "goals" with value:
      """
      [
        {"filter": "Red", "binning": "1x1", "integration": "2h", "fallback_sub": "3m"},
        {"filter": "Blue", "binning": "1x1", "integration": "2h", "fallback_sub": "2m", "desired_count": 3}
      ]
      """
    Then the tool call should succeed
    And the validation should report invalid
    And the validation errors should include path "goals[0].fallback_sub"
    And the validation errors should include path "goals[1].desired_count"
