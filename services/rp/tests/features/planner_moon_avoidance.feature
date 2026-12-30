@serial
Feature: Planner Moon avoidance
  `get_next_target` holds a goal back while the Moon is too near its
  target for the goal's filter (rp.md § Moon Avoidance). Each filter's
  rule lives in `planner.moon_avoidance`: a `default` and a `filters`
  table by exact slot name, each a pair `{distance_degrees, width_days}`.
  A goal requires `distance_degrees / (1 + (t / width_days)^2)` degrees of
  separation, t the days from full Moon, and is allowed when its filter
  has no rule, or when, at the call's time and at the end of its
  window, the Moon is below the horizon or at least that far away. The
  window is the one bullet 1 judges the target's altitude over: its
  next exposure, plus `planner.acquisition_margin` (5 minutes unless
  configured) when the caller is to acquire the target or to change the
  filter in the wheel for it.

  A target survives while one of its unfinished goals is allowed, and
  its next exposure is the allowed goal whose rule requires the most
  separation now, then plan order. When the Moon alone held back a
  target above its floor the answer is `moon_avoidance`. A target with
  `scheduling.avoid_moon: false` has no rule for any goal. A plan-less
  target is judged by the caller's `fallback_exposure {filter,
  duration}`, or by `default` without one. Without a `moon_avoidance`
  block nothing is held back.

  While the Moon is below the horizon, the targets that transit as well
  as the best of them (within half an hour of hour angle) and every
  target within `moon_avoidance.dark_sky_zenith_distance_degrees` of the
  zenith (30 degrees unless configured) compete for the hour. They are
  ranked by the separation their next exposure's rule requires, ahead of
  their progress and the filter in the wheel, a transiting target before
  one that is not when they require the same, and the caller's current
  target holds while it is one of them and none requires more than it
  does.
  With the Moon up they are ranked as without Moon avoidance.

  Every scenario uses the rules below and asks at a pinned time at the
  configured site (latitude 51.0786, longitude -0.2944):

  - 2026-01-03T00:00:00Z, a nearly full Moon (Sun-Moon elongation 172.6
    degrees, 0.6 days from full) 66 degrees up at RA 6.483 h, Dec +27.83:
    the default rule requires 119.8 degrees, the Ha rule 59.6. A target
    at RA 6.483 h, Dec -47.17 stands 75 degrees from it; at Dec -22.17,
    50 degrees; at RA 18.483 h, Dec 0, 152 degrees.
  - 2026-03-20T22:00:00Z, a crescent Moon 11.6 degrees below the horizon
    at RA 1.417 h, Dec +12.99; a target at RA 1.417 h, Dec 0 stands 13
    degrees from it. The local sidereal time is about 9.88 h: a target at
    RA 9.88 h, Dec 0 transits 39 degrees up, one at RA 9.68 h stands 12
    minutes past its transit, clear of the meridian for a caller that
    acquires it, and one at RA 7.88 h stands 2 h west of the meridian,
    71 degrees up at Dec +50 and 24 degrees up at Dec -10.
  - 2026-03-06T21:51:00Z, under a dark sky (the Sun 35.9 degrees down),
    a waning Moon (Sun-Moon elongation 139.3 degrees, 3.3 days from full,
    where the default rule requires 113.5 degrees) 0.33 degrees below the
    horizon and rising: still 0.20 degrees below it a minute later, 0.49
    degrees up six minutes later. A target at RA 13.541 h, Dec -33.87
    stands 20 degrees from it.

  At any phase the default rule requires more separation than the Ha
  rule.

  Every target is always visible (its altitude floor is -90 degrees), so
  only the Moon decides.

  Background:
    Given a running Alpaca simulator
    And rp is configured with site latitude 51.0786 longitude -0.2944
    And rp's filter wheel names its slots "Luminance, Red, Green, Blue, Ha"
    And rp's planner holds goals to these Moon rules:
      | filter    | distance_degrees | width_days |
      | (default) | 120              | 14         |
      | Ha        | 60               | 7          |

  Scenario: A full Moon 75 degrees away holds Luminance back and lets Ha through
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Field" at ra_hours 6.483 dec_degrees -47.17 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 300s              | 10            |
      | Ha        | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "best_transiting_candidate"
    And the result filter should be "Ha"

  Scenario: A target whose every goal the Moon holds back answers moon_avoidance
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Near Moon" at ra_hours 6.483 dec_degrees -22.17 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 300s              | 10            |
      | Ha        | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "moon_avoidance"
    And the result target should be null

  Scenario: A target far enough from the full Moon takes Luminance
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Near Moon" at ra_hours 6.483 dec_degrees -22.17 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 300s              | 10            |
    And the MCP client has added the always-visible target "Opposite Moon" at ra_hours 18.483 dec_degrees 0.0 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "opposite-moon"
    And the result filter should be "Luminance"

  Scenario: With the Moon down the strictest goal goes first, before plan order
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Crescent Field" at ra_hours 1.417 dec_degrees 0.0 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Ha        | 1x1     | 300s              | 10            |
      | Luminance | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the result reason should be "best_transiting_candidate"
    And the result filter should be "Luminance"

  # "Narrowband Field" and "Broadband Field" share a position, so they
  # tie on transit. Broadband Field has one of its two Luminance frames
  # and Narrowband Field none of its Ha frames, so progress would
  # recommend Narrowband Field.
  Scenario: With the Moon down a tied target with broadband work wins over a narrowband-only one with less progress
    Given rp is configured with frame naming
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Narrowband Field" at ra_hours 1.417 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Ha     | 1x1     | 2m                | 2             |
    And the MCP client has added the always-visible target "Broadband Field" at ra_hours 1.417 dec_degrees 0.0 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 2m                | 2             |
    And the data directory contains these frames:
      | path                                                                                             | sidecar |
      | broadband-field/2026-03-20/Light/broadband-field_Luminance_1x1_0001_2m_fpos_0_-10C_aaaaaaa1.fits | absent  |
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "broadband-field"
    And the result filter should be "Luminance"

  Scenario: With the Moon down a narrowband-only current target yields to a tied target with broadband work
    Given rp is configured with frame naming
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Narrowband Field" at ra_hours 1.417 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Ha     | 1x1     | 2m                | 2             |
    And the MCP client has added the always-visible target "Broadband Field" at ra_hours 1.417 dec_degrees 0.0 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 2m                | 2             |
    And the data directory contains these frames:
      | path                                                                                             | sidecar |
      | broadband-field/2026-03-20/Light/broadband-field_Luminance_1x1_0001_2m_fpos_0_-10C_aaaaaaa1.fits | absent  |
    When the MCP client calls "get_next_target" with current target "narrowband-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "broadband-field"

  # The same two targets, 152 degrees from the full Moon, where it allows
  # both goals. Store order, by slug, would recommend Broadband Field.
  Scenario: With the Moon up a tied target with less progress wins, whatever its filter
    Given rp is configured with frame naming
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Broadband Field" at ra_hours 18.483 dec_degrees 0.0 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 2m                | 2             |
    And the MCP client has added the always-visible target "Narrowband Field" at ra_hours 18.483 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Ha     | 1x1     | 2m                | 2             |
    And the data directory contains these frames:
      | path                                                                                             | sidecar |
      | broadband-field/2026-01-02/Light/broadband-field_Luminance_1x1_0001_2m_fpos_0_-10C_aaaaaaa1.fits | absent  |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "narrowband-field"
    And the result filter should be "Ha"

  Scenario: With the Moon down a target with broadband work 71 degrees up wins over a transiting narrowband-only one
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Narrowband Field" at ra_hours 9.88 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Ha     | 1x1     | 2m                | 2             |
    And the MCP client has added the always-visible target "High Field" at ra_hours 7.88 dec_degrees 50.0 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 2m                | 2             |
    When the MCP client calls "get_next_target" with current target "narrowband-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "high-field"
    And the result filter should be "Luminance"

  Scenario: With the Moon down a target with broadband work 24 degrees up loses to a transiting narrowband-only one
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Narrowband Field" at ra_hours 9.68 dec_degrees 0.0 with goals:
      | filter | binning | exposure_duration | desired_count |
      | Ha     | 1x1     | 2m                | 2             |
    And the MCP client has added the always-visible target "Low Field" at ra_hours 7.88 dec_degrees -10.0 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 2m                | 2             |
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "narrowband-field"
    And the result filter should be "Ha"

  # "High Field" has one of its two Luminance frames and "Band Field" none,
  # so a caller that named no current target would be sent to Band Field.
  Scenario: With the Moon down a current target near the zenith holds against a transiting target that requires the same
    Given rp is configured with frame naming
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Band Field" at ra_hours 9.68 dec_degrees 0.0 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 2m                | 2             |
    And the MCP client has added the always-visible target "High Field" at ra_hours 7.88 dec_degrees 50.0 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 2m                | 2             |
    And the data directory contains these frames:
      | path                                                                                 | sidecar |
      | high-field/2026-03-20/Light/high-field_Luminance_1x1_0001_2m_fpos_0_-10C_aaaaaaa1.fits | absent  |
    When the MCP client calls "get_next_target" with current target "high-field" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "high-field"

  Scenario: A target that opts out of Moon avoidance takes its first goal beside the full Moon
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Calibration Field" at ra_hours 6.483 dec_degrees -22.17, opted out of Moon avoidance, with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 300s              | 10            |
      | Ha        | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "best_transiting_candidate"
    And the result filter should be "Luminance"

  Scenario: The target store's default opts a target that leaves avoid_moon unset out
    Given rp is configured with a target-store default that opts out of Moon avoidance
    And rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Near Moon" at ra_hours 6.483 dec_degrees -22.17 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 300s              | 10            |
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "best_transiting_candidate"
    And the result filter should be "Luminance"

  Scenario: A plan-less target is judged by the caller's fallback filter
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Bare Field" at ra_hours 6.483 dec_degrees -47.17
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z" with fallback exposure "Ha" for "300s"
    Then the tool call should succeed
    And the result reason should be "best_transiting_candidate"
    And the recommended target should be "bare-field"
    And the result filter should be null

  Scenario: A plan-less target whose fallback filter the Moon holds back answers moon_avoidance
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Bare Field" at ra_hours 6.483 dec_degrees -47.17
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z" with fallback exposure "Luminance" for "300s"
    Then the tool call should succeed
    And the result reason should be "moon_avoidance"

  Scenario: A plan-less target without a fallback exposure takes the default rule
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Bare Field" at ra_hours 6.483 dec_degrees -47.17
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z"
    Then the tool call should succeed
    And the result reason should be "moon_avoidance"

  Scenario: A fallback exposure whose duration is not a duration is refused
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    When the MCP client calls "get_next_target" at time "2026-01-03T00:00:00Z" with fallback exposure "Ha" for "five minutes"
    Then the tool call should fail
    And the tool error message should mention "fallback_exposure.duration"

  Scenario: A new target whose frame after its acquisition would end under the risen Moon is held back
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Moonrise Field" at ra_hours 13.541 dec_degrees -33.87 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 60s               | 10            |
    When the MCP client calls "get_next_target" at time "2026-03-06T21:51:00Z"
    Then the tool call should succeed
    And the result reason should be "moon_avoidance"
    And the result target should be null

  Scenario: The current target whose next frame ends before moonrise is recommended
    Given rp is running with a mount on the simulator
    And an MCP client connected to rp
    And the MCP client has added the always-visible target "Moonrise Field" at ra_hours 13.541 dec_degrees -33.87 with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 60s               | 10            |
    When the MCP client calls "get_next_target" with current target "moonrise-field" at time "2026-03-06T21:51:00Z"
    Then the tool call should succeed
    And the recommended target should be "moonrise-field"
    And the result filter should be "Luminance"
