@serial
Feature: Planner meridian hold
  On a mount that changes pier side, `get_next_target` does not hand a
  caller a new target that is about to cross the meridian while the
  target it is imaging can go on (rp.md § Decision Logic bullet 5). A
  target acquired before its transit is flipped when it crosses; the
  same target acquired once it is clear of the meridian lands on the
  side of the pier it keeps, and is not flipped that night.

  A target waits while the caller's `current_target` names another
  target that is still viable, as long as its own hour angle lies from
  `planner.meridian_hold.before` (30 minutes unless configured) east of
  the meridian to `planner.meridian_hold.after` (5 minutes) west of it.
  The current target is recommended meanwhile, however far it stands
  from the meridian, unless a target that is already past the meridian
  and clear of it, within half an hour of hour angle of the waiting
  one, can take over. A target east of the meridian never takes the
  waiting one's place: it would be flipped in its turn. A mosaic's next
  panel waits for the panel the caller is imaging in the same way. No
  target waits for its flip if the caller names no current target or if
  the target it names is not viable. While the Moon is below the
  horizon, a target whose next exposure needs a darker sky than the
  current target's takes over ahead of its flip, as it does anywhere
  else in the sky.

  No target at all is acquired while it crosses the meridian, from
  `planner.acquisition_margin` (5 minutes unless configured) ahead of
  its transit to `planner.meridian_hold.after` past it: the slew would
  put the mount on one side of the pier and the centring on the other.
  That holds for a caller's first target, for the target it is imaging
  when it acquires that one again, and with the Moon down. Another
  viable target is recommended, and with none the answer is
  `meridian_crossing`, a wait of minutes.

  Nothing waits if the mount reports no pier side: a rig without a
  mount, a mount that answers `Unknown` or `NOT_IMPLEMENTED`, a
  disconnected mount or a failed read.

  `before` and `after` are each a humantime duration of at most 2 hours;
  `meridian_hold` takes no other key, and anything else fails startup.
  Both at "0s" leave nothing waiting.

  Every scenario asks at 2026-03-20T22:00:00Z at latitude 51.0786,
  longitude -0.2944, where the local sidereal time is 9.877 h, under a
  dark sky with the Moon below the horizon. "Old Field", at RA 8.08 h,
  stands 1 h 48 min west of the meridian, further than half an hour
  beyond any "New Field" here, so without the hold it yields to it.
  "New Field" stands 12 minutes east of the meridian at RA 10.08 h, 36
  minutes east of it at RA 10.48 h, 3 minutes east of it at RA 9.93 h,
  3 minutes west of it at RA 9.83 h, and 12 minutes west of it at RA
  9.68 h. Every target's altitude floor is -90 degrees unless a scenario
  says otherwise.

  Scenario: A new target 12 minutes ahead of its transit waits while the current target can go on
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Old Field" at ra_hours 8.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    And the MCP client has added a target named "New Field" at ra_hours 10.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" with current target "old-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "old-field"

  Scenario: A new target 12 minutes past its transit takes over
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Old Field" at ra_hours 8.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    And the MCP client has added a target named "New Field" at ra_hours 9.68 dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" with current target "old-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "new-field"

  Scenario: A new target 36 minutes ahead of its transit takes over
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Old Field" at ra_hours 8.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    And the MCP client has added a target named "New Field" at ra_hours 10.48 dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" with current target "old-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "new-field"

  Scenario: A target further east does not take the place of the one that waits
    "Later Field" is an hour east of the meridian: outside the hold,
    and outside the half hour the tie band gives "New Field".
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Old Field" at ra_hours 8.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    And the MCP client has added a target named "New Field" at ra_hours 10.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    And the MCP client has added a target named "Later Field" at ra_hours 10.88 dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" with current target "old-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "old-field"

  Scenario: A target already past the meridian takes over while another waits
    "Clear Field" is 12 minutes west of the meridian, 24 minutes of hour
    angle from "New Field".
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Old Field" at ra_hours 8.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    And the MCP client has added a target named "New Field" at ra_hours 10.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    And the MCP client has added a target named "Clear Field" at ra_hours 9.68 dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" with current target "old-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "clear-field"

  Scenario: A caller that names no current target is given a target it acquires before it crosses
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Old Field" at ra_hours 8.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    And the MCP client has added a target named "New Field" at ra_hours 10.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "new-field"

  Scenario Outline: A caller's first target is not one it would acquire while it crosses the meridian
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "New Field" at ra_hours <new_field_ra> dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the result reason should be "meridian_crossing"
    And the result target should be null

    Examples:
      | new_field_ra |
      | 9.93         |
      | 9.83         |

  Scenario: A target clear of the meridian is acquired in place of one that crosses it
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "New Field" at ra_hours 9.93 dec_degrees 0.0 with min_altitude_degrees -90.0
    And the MCP client has added a target named "Old Field" at ra_hours 8.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "old-field"

  Scenario: The current target is imaged through the meridian, and not acquired again there
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "New Field" at ra_hours 9.93 dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" with current target "new-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "new-field"
    When the MCP client calls "get_next_target" to acquire its current target "new-field" again at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the result reason should be "meridian_crossing"

  Scenario: On a rig without a mount a first target on the meridian is recommended
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running without a mount
    And an MCP client connected to rp
    And the MCP client has added a target named "New Field" at ra_hours 9.93 dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "new-field"

  # Panel 1 has had five hours of exposure tonight, more than its block,
  # so the blocks give the call panel 2 (planner_mosaic_blocks.feature).
  # The two panels stand one above the other, at the mosaic's own right
  # ascension.
  Scenario Outline: A mosaic's next panel waits round its transit while the current panel can go on
    Given a running Alpaca simulator
    And rp is running with a mount on the simulator and a train that images mosaics
    And an MCP client connected to rp
    And the MCP client has added the always-visible mosaic "M31" at ra_hours <mosaic_ra> dec_degrees 0.0 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15} and goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 1h                | 20            |
    And the data directory contains these frames:
      | path                                                                             | sidecar |
      | m31--p1/2026-03-20/Light/m31--p1_Luminance_1x1_0001_1h_fpos_1_-10C_aaaaaaa1.fits | absent  |
      | m31--p1/2026-03-20/Light/m31--p1_Luminance_1x1_0002_1h_fpos_1_-10C_aaaaaaa2.fits | absent  |
      | m31--p1/2026-03-20/Light/m31--p1_Luminance_1x1_0003_1h_fpos_1_-10C_aaaaaaa3.fits | absent  |
      | m31--p1/2026-03-20/Light/m31--p1_Luminance_1x1_0004_1h_fpos_1_-10C_aaaaaaa4.fits | absent  |
      | m31--p1/2026-03-20/Light/m31--p1_Luminance_1x1_0005_1h_fpos_1_-10C_aaaaaaa5.fits | absent  |
    When the MCP client calls "get_next_target" with train "main" and current target "m31--p1" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "<recommended>"

    Examples:
      | mosaic_ra | recommended |
      | 10.48     | m31--p2     |
      | 10.08     | m31--p1     |
      | 9.93      | m31--p1     |
      | 9.68      | m31--p2     |

  # At declination 0 no target of this site climbs past 39 degrees, so a
  # floor of 80 degrees leaves "Old Field" below it.
  Scenario: A current target below its floor holds nothing
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Old Field" at ra_hours 8.08 dec_degrees 0.0 with min_altitude_degrees 80.0
    And the MCP client has added a target named "New Field" at ra_hours 10.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" with current target "old-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "new-field"

  Scenario: On a rig without a mount nothing waits for the meridian
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running without a mount
    And an MCP client connected to rp
    And the MCP client has added a target named "Old Field" at ra_hours 8.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    And the MCP client has added a target named "New Field" at ra_hours 10.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" with current target "old-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "new-field"

  Scenario Outline: The hold runs from `before` ahead of a new target's transit to `after` past it
    Given rp's planner holds a new target from "<before>" ahead of its transit to "<after>" past it
    And a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added a target named "Old Field" at ra_hours 8.08 dec_degrees 0.0 with min_altitude_degrees -90.0
    And the MCP client has added a target named "New Field" at ra_hours <new_field_ra> dec_degrees 0.0 with min_altitude_degrees -90.0
    When the MCP client calls "get_next_target" with current target "old-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "<recommended>"

    Examples:
      | new_field_ra | before | after | recommended |
      | 10.48        | 1h     | 5m    | old-field   |
      | 10.08        | 10m    | 5m    | new-field   |
      | 9.68         | 30m    | 20m   | old-field   |
      | 9.68         | 30m    | 10m   | new-field   |
      | 10.08        | 0s     | 0s    | new-field   |

  # The rules and the Moon are those of planner_moon_avoidance.feature:
  # the default rule requires more separation than the Ha rule at any
  # phase, so Luminance needs a darker sky than Ha.
  Scenario: With the Moon down a new target with broadband work takes over ahead of its transit
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp's filter wheel names its slots "Luminance, Red, Green, Blue, Ha"
    And rp's planner holds goals to these Moon rules:
      | filter    | distance_degrees | width_days |
      | (default) | 120              | 14         |
      | Ha        | 60               | 7          |
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Old Field" at ra_hours 8.08 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Ha     | 1x1     | 2m                | 2             |
    And the MCP client has added the always-visible target "New Field" at ra_hours 10.08 dec_degrees 0.0 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 2m                | 2             |
    When the MCP client calls "get_next_target" with current target "old-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "new-field"

  Scenario: With the Moon down a new target with broadband work is not acquired while it crosses
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp's filter wheel names its slots "Luminance, Red, Green, Blue, Ha"
    And rp's planner holds goals to these Moon rules:
      | filter    | distance_degrees | width_days |
      | (default) | 120              | 14         |
      | Ha        | 60               | 7          |
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Old Field" at ra_hours 8.08 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Ha     | 1x1     | 2m                | 2             |
    And the MCP client has added the always-visible target "New Field" at ra_hours 9.93 dec_degrees 0.0 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 2m                | 2             |
    When the MCP client calls "get_next_target" with current target "old-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "old-field"

  Scenario: With the Moon down a new target that needs no darker sky waits ahead of its transit
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp's filter wheel names its slots "Luminance, Red, Green, Blue, Ha"
    And rp's planner holds goals to these Moon rules:
      | filter    | distance_degrees | width_days |
      | (default) | 120              | 14         |
      | Ha        | 60               | 7          |
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Old Field" at ra_hours 8.08 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Ha     | 1x1     | 2m                | 2             |
    And the MCP client has added the always-visible target "New Field" at ra_hours 10.08 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Ha     | 1x1     | 2m                | 2             |
    When the MCP client calls "get_next_target" with current target "old-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "old-field"

  Scenario Outline: rp refuses a meridian hold that is not two durations of at most 2 hours
    Given an rp config whose planner sets "meridian_hold" to the JSON <value>
    When rp attempts to start
    Then rp should fail to start

    Examples:
      | value              |
      | {"before": "5h"}   |
      | {"after": "5h"}    |
      | {"before": "soon"} |
      | {"after": -5}      |
      | {"until": "5m"}    |
      | "30m"              |

  Scenario Outline: rp starts with a meridian hold at the edges of its range
    Given an rp config whose planner sets "meridian_hold" to the JSON <value>
    When rp attempts to start
    Then rp should start successfully

    Examples:
      | value                            |
      | {"before": "0s", "after": "0s"}  |
      | {"before": "2h", "after": "2h"}  |
      | {"after": "10m"}                 |
      | {}                               |
