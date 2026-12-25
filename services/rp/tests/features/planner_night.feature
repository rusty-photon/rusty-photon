@serial
Feature: Every target's night
  `get_night` answers what tonight holds for every target in the store,
  pending ones as well as active, each judged alone by the planner's own
  rules (rp.md § The Night): its windows, the spans of the dark when it
  stands at or above its altitude floor; its transit, the step it stands
  highest; the least separation from the Moon while the Moon is up over
  its windows; and the spans of its windows when the Moon holds back each
  goal it has left, and every one of them. The night is the night date's
  local noon to the next, stepped every 5 minutes, and every time the
  answer carries is a step: an event's is the first step past it, a
  span's ends the first and last step it holds at. Without `night`, the
  read answers the night the call's time falls in, or the next once that
  night's Sun has risen.

  A goal is held at a step when the Moon is up and nearer the target
  than the goal's filter's rule allows at that step alone. Nothing is
  held for a target that opts out, for a goal with its frames, or for a
  target with all its frames. A plan-less target is held by the rule of
  `fallback_exposure`'s filter, or by `default` without one.

  Every scenario reads the night of 2026-01-02 at the site at latitude
  51.0786, longitude -0.2944 (Europe/London, so local noon is 12:00 UTC),
  where the planner needs the Sun 18 degrees down. An independent
  computation of that night (NOAA's solar position, the target
  altitudes without refraction) puts sunset at about 16:05 UTC, the dark
  from about 18:10 until about 06:00, and sunrise at about 08:10; a
  target at RA 5.5 h, Dec 0 above 30 degrees from about 20:15 until
  about 01:05, transiting at about 22:40, 38.9 degrees up; and one at
  RA 5.5 h, Dec -30 never above 30 degrees, transiting at about 22:40,
  8.9 degrees up. rp's own steps are checked against its own
  `get_sun_position` and `compute_alt_az`, which include refraction, and
  against those times within 10 minutes. The Moon is full on 2026-01-03,
  nearly fully lit and up across the dark, near RA 6.48 h, Dec +27.8: a
  target at RA 6.483 h, Dec -47.17 stands about 75 degrees from it, one
  at Dec -22.17 about 50 degrees. There the default rule below requires
  about 120 degrees and the Ha rule about 60.

  Scenario: The night's sunset, dark and sunrise are the steps the Sun crosses the horizon and 18 degrees down
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    When the MCP client calls "get_night" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the night read is the night of "2026-01-02"
    And the night's sunset, dark and sunrise are the steps where get_sun_position crosses the horizon and -18 degrees
    And the night is dark from about "2026-01-02T18:10:00Z" until about "2026-01-03T06:00:00Z", within 10 minutes
    And the night's sunset is about "2026-01-02T16:05:00Z" and its sunrise about "2026-01-03T08:10:00Z", within 10 minutes
    And the night's Moon is at least 0.99 lit and up across the dark

  Scenario: Without a night, a call before sunrise reads the night in progress and a call after it the coming night
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    When the MCP client calls "get_night" at time "2026-01-03T07:00:00Z"
    Then the tool call should succeed
    And the night read is the night of "2026-01-02"
    When the MCP client calls "get_night" at time "2026-01-03T10:00:00Z"
    Then the tool call should succeed
    And the night read is the night of "2026-01-03"
    When the MCP client calls "get_night" for the night "2026-01-05" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the night read is the night of "2026-01-05"

  Scenario: A target's windows are the dark steps it stands at or above its floor, pending targets included, and its transit the step it stands highest
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Belt" at ra_hours 5.5 dec_degrees 0.0 with min_altitude_degrees 30
    And the MCP client has added the pending target "Pending Belt" at ra_hours 5.5 dec_degrees 0.0 with min_altitude_degrees 30
    And the MCP client has added a target named "Low" at ra_hours 5.5 dec_degrees -30.0 with min_altitude_degrees 30
    When the MCP client calls "get_night" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the night's target "belt" is active
    And the night's target "pending-belt" is pending
    And the windows of "belt" are the dark steps where compute_alt_az puts it at or above its floor of 30 degrees
    And "belt" stands above its floor in one window from about "2026-01-02T20:15:00Z" until about "2026-01-03T01:05:00Z", within 10 minutes
    And the windows of "pending-belt" are those of "belt"
    And "belt" transits at about "2026-01-02T22:40:00Z", 38.9 degrees up, within 10 minutes and 0.2 degrees
    And "low" has no window tonight
    And "low" transits at about "2026-01-02T22:40:00Z", 8.9 degrees up, within 10 minutes and 0.2 degrees

  Scenario: The full Moon holds back a goal its rule keeps it from, not one whose rule allows it, and the target only when every goal left is held
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp's filter wheel names its slots "Luminance, Red, Green, Blue, Ha"
    And rp's planner holds goals to these Moon rules:
      | filter    | distance_degrees | width_days |
      | (default) | 120              | 14         |
      | Ha        | 60               | 7          |
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Far Field" at ra_hours 6.483 dec_degrees -47.17 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 300s              | 10            |
      | Ha        | 1x1     | 300s              | 10            |
    And the MCP client has added the always-visible target "Near Field" at ra_hours 6.483 dec_degrees -22.17 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 300s              | 10            |
      | Ha        | 1x1     | 300s              | 10            |
    When the MCP client calls "get_night" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the windows of "far-field" span the dark
    And goal 1 of "far-field" is held by the Moon across its windows
    And goal 2 of "far-field" is not held by the Moon
    And "far-field" is not held by the Moon
    And goal 1 of "near-field" is held by the Moon across its windows
    And goal 2 of "near-field" is held by the Moon across its windows
    And "near-field" is held by the Moon across its windows
    And the Moon separation of "far-field" is the least compute_moon_separation over its windows while the Moon is up

  Scenario: Nothing is held for a target that opts out of Moon avoidance or one with all its frames
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp's filter wheel names its slots "Luminance, Red, Green, Blue, Ha"
    And rp's planner holds goals to these Moon rules:
      | filter    | distance_degrees | width_days |
      | (default) | 120              | 14         |
      | Ha        | 60               | 7          |
    And rp is configured with frame naming
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Opted Field" at ra_hours 6.483 dec_degrees -22.17, opted out of Moon avoidance, with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 2m                | 10            |
    And the MCP client has added the always-visible target "Done Field" at ra_hours 6.483 dec_degrees -22.17 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 2m                | 1             |
    And the data directory contains these frames:
      | path                                                                                 | sidecar |
      | done-field/2026-01-02/Light/done-field_Luminance_1x1_0001_2m_fpos_0_-10C_aaaaaaa1.fits | absent  |
    When the MCP client calls "get_night" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And goal 1 of "opted-field" is not held by the Moon
    And "opted-field" is not held by the Moon
    And goal 1 of "done-field" is not held by the Moon
    And "done-field" is not held by the Moon

  Scenario: A plan-less target is held by the default rule, or by its fallback exposure's filter's
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp's filter wheel names its slots "Luminance, Red, Green, Blue, Ha"
    And rp's planner holds goals to these Moon rules:
      | filter    | distance_degrees | width_days |
      | (default) | 120              | 14         |
      | Ha        | 60               | 7          |
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Bare Field" at ra_hours 6.483 dec_degrees -47.17
    When the MCP client calls "get_night" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And "bare-field" is held by the Moon across its windows
    When the MCP client calls "get_night" at time "2026-01-03T00:00:00Z" with fallback exposure filter "Ha"
    Then the tool call should succeed
    And "bare-field" is not held by the Moon

  Scenario: Without a site the read is the planner's site error
    Given a running Alpaca simulator
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    When the MCP client calls "get_night" at time "2026-01-03T00:00:00Z"
    Then the tool call should fail
    And the tool error message should mention "site not configured"
