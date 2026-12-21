@serial
Feature: Planner altitude gating against the target store
  `get_next_target` eliminates a target-store target below its altitude
  floor, or one that would sink below it before its next frame ends. The
  floor comes from `target.scheduling.min_altitude_degrees`, falling back
  to `target_store.default_scheduling.min_altitude_degrees` from config
  and then to the planner-wide `planner.min_altitude_degrees` (rp.md
  § Target Store, § Decision Logic (inside `get_next_target`)).

  # The evaluation time is pinned to true astronomical night at this
  # site (matching planner.feature's equinox convention) — otherwise
  # the no-survivors branch could land on wait_for_twilight or
  # end_of_session depending on the real wall-clock the suite runs at.
  Scenario: A store-backed target below its per-target altitude floor is eliminated
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Below Floor" at ra_hours 0.0 dec_degrees 0.0 with min_altitude_degrees 90
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the result reason should be "all_below_min_altitude"

  Scenario: A store-backed target with no override falls back to the configured default floor
    Given rp is configured with a target-store default minimum altitude of 90 degrees
    And a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "No Override" at ra_hours 0.0 dec_degrees 0.0
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the result reason should be "all_below_min_altitude"

  # A target is also eliminated when it would sink below its floor
  # before its next frame ends. Its window starts at the call's time and
  # lasts its next exposure, plus `planner.acquisition_margin` (5 minutes
  # unless configured) when the caller is to acquire it (it is not the
  # `current_target` the caller names, or the caller names none) or to
  # change its filter (its next frame is through a filter other than the
  # one in the wheel).
  #
  # "Setting Field", at RA 6.15 h, Dec 0, takes the planner-wide floor of
  # 20 degrees. At 2026-03-20T22:00:00Z it stands 20.85 degrees up in the
  # west and sinks through 20 degrees at 22:06:04: 20.43 degrees at the
  # end of a 3-minute frame, 19.73 at the end of 5 minutes' acquisition
  # and a 3-minute frame, 19.45 at the end of a 10-minute frame.
  Scenario: The current target whose next frame ends above its floor is recommended
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Setting Field" at ra_hours 6.15 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 3m                | 10            |
    When the MCP client calls "get_next_target" with current target "setting-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "setting-field"
    And the recommended target's display name should be "Setting Field"

  Scenario: A current target that would sink below its floor during its next frame is not recommended
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Setting Field" at ra_hours 6.15 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 10m               | 10            |
    When the MCP client calls "get_next_target" with current target "setting-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the result reason should be "all_below_min_altitude"
    And the result target should be null

  # "Far Field", always visible at RA 0 h, stands 9.9 h of hour angle from
  # the meridian, and "Setting Field" 3.7 h: the setting field wins the
  # transit preference whenever it survives.
  Scenario: A new target that would sink below its floor during its acquisition and next frame yields to the next target
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Setting Field" at ra_hours 6.15 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 3m                | 10            |
    And the MCP client has added the always-visible target "Far Field" at ra_hours 0.0 dec_degrees 0.0
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "far-field"

  Scenario: With no acquisition margin a new target is judged by its next frame alone
    Given rp's planner allows "0s" for a new target's acquisition
    And a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Setting Field" at ra_hours 6.15 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 3m                | 10            |
    And the MCP client has added the always-visible target "Far Field" at ra_hours 0.0 dec_degrees 0.0
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "setting-field"

  Scenario: A current target whose next frame changes the filter in the wheel takes the acquisition margin
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a camera and filter wheel on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Setting Field" at ra_hours 6.15 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 3m                | 10            |
    And the MCP client has added the always-visible target "Far Field" at ra_hours 0.0 dec_degrees 0.0
    When the MCP client calls "set_filter" with filter wheel "main-fw" and filter "Blue"
    And the MCP client calls "get_next_target" with current target "setting-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "far-field"
