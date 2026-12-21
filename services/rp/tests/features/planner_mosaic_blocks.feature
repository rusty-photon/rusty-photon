Feature: The planner gives each panel of a mosaic its block
  A mosaic takes its night in blocks (rp.md § Mosaic Blocks). The
  planner forecasts the time it will give the mosaic tonight, running
  its own decision logic forward over the night in 5-minute steps from
  the progress every target had when the night began, and divides that
  time evenly among the panels still short of their goals, one block
  each, taken in order of least progress when the night began and then
  panel number. A block is measured in the exposure time a panel takes
  tonight, by the frames under tonight's night date. The panel
  recommended is the first in the order still short of its block; once
  every panel has had its block, the mosaic's time goes round the order
  again. A block is never shorter than `planner.min_panel_block`
  (30 minutes unless configured).

  A mosaic is one candidate in the decision logic: the panel its blocks
  give the call, judged at that panel's centre by the mosaic's goals and
  that panel's progress. Only mosaics of the call's `train_id` are
  candidates. The recommendation's `target` is the panel, its `slug`,
  `display_name` and `coord` the panel's, with `mosaic` naming the
  mosaic's slug, the panel's number and how many panels it has.

  These scenarios run rp with the mosaic rig of `target_mosaics.feature`
  at latitude 51.0786, longitude -0.2944, and ask at
  2026-03-20T22:00:00Z, in astronomical night (the night of 2026-03-20).
  Its mosaic is circumpolar and always above its floor, and the only
  target, so the forecast gives it every dark step from the call to the
  morning's astronomical twilight, a little over six hours: two panels
  short of their goals take blocks of a little over three hours each.

  Background:
    Given rp is running with a target store, frame naming and a mosaic rig
    And an MCP client connected to rp
    And the MCP client has added the always-visible mosaic "M31" at ra_hours 0.712 dec_degrees 61.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15} and goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 1h                | 20            |

  Scenario: The panel least advanced when the night began takes the first block
    Given the data directory contains these frames:
      | path                                                                             | sidecar |
      | m31--p1/2026-03-18/Light/m31--p1_Luminance_1x1_0001_1h_fpos_1_-10C_aaaaaaa1.fits | absent  |
      | m31--p1/2026-03-18/Light/m31--p1_Luminance_1x1_0002_1h_fpos_1_-10C_aaaaaaa2.fits | absent  |
    When the MCP client calls "get_next_target" with train "main" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "m31--p2"
    And the recommended target's display name should be "M31 P2"
    And the recommended target's mosaic should be {"slug": "m31", "panel": 2, "panels": 2}

  # Panel 1 was the less advanced when the night began, and has had five
  # hours of exposure tonight: more than its block. Panel 2 now has
  # more frames than panel 1, but it has had none of its block yet.
  Scenario: A panel whose block is spent yields to the next panel short of its block
    Given the data directory contains these frames:
      | path                                                                             | sidecar |
      | m31--p1/2026-03-20/Light/m31--p1_Luminance_1x1_0001_1h_fpos_1_-10C_aaaaaaa1.fits | absent  |
      | m31--p1/2026-03-20/Light/m31--p1_Luminance_1x1_0002_1h_fpos_1_-10C_aaaaaaa2.fits | absent  |
      | m31--p1/2026-03-20/Light/m31--p1_Luminance_1x1_0003_1h_fpos_1_-10C_aaaaaaa3.fits | absent  |
      | m31--p1/2026-03-20/Light/m31--p1_Luminance_1x1_0004_1h_fpos_1_-10C_aaaaaaa4.fits | absent  |
      | m31--p1/2026-03-20/Light/m31--p1_Luminance_1x1_0005_1h_fpos_1_-10C_aaaaaaa5.fits | absent  |
      | m31--p2/2026-03-18/Light/m31--p2_Luminance_1x1_0001_1h_fpos_1_-10C_bbbbbbb1.fits | absent  |
      | m31--p2/2026-03-18/Light/m31--p2_Luminance_1x1_0002_1h_fpos_1_-10C_bbbbbbb2.fits | absent  |
      | m31--p2/2026-03-18/Light/m31--p2_Luminance_1x1_0003_1h_fpos_1_-10C_bbbbbbb3.fits | absent  |
      | m31--p2/2026-03-18/Light/m31--p2_Luminance_1x1_0004_1h_fpos_1_-10C_bbbbbbb4.fits | absent  |
      | m31--p2/2026-03-18/Light/m31--p2_Luminance_1x1_0005_1h_fpos_1_-10C_bbbbbbb5.fits | absent  |
      | m31--p2/2026-03-18/Light/m31--p2_Luminance_1x1_0006_1h_fpos_1_-10C_bbbbbbb6.fits | absent  |
    When the MCP client calls "get_next_target" with train "main" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "m31--p2"

  # The same panel 1 with two hours tonight is still inside its block.
  Scenario: A panel inside its block keeps the mosaic's call
    Given the data directory contains these frames:
      | path                                                                             | sidecar |
      | m31--p1/2026-03-20/Light/m31--p1_Luminance_1x1_0001_1h_fpos_1_-10C_aaaaaaa1.fits | absent  |
      | m31--p1/2026-03-20/Light/m31--p1_Luminance_1x1_0002_1h_fpos_1_-10C_aaaaaaa2.fits | absent  |
      | m31--p2/2026-03-18/Light/m31--p2_Luminance_1x1_0001_1h_fpos_1_-10C_bbbbbbb1.fits | absent  |
    When the MCP client calls "get_next_target" with train "main" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the recommended target should be "m31--p1"
    And the recommended target's mosaic should be {"slug": "m31", "panel": 1, "panels": 2}

  Scenario: A mosaic is a candidate only for its own train
    When the MCP client calls "get_next_target" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the result reason should be "no_targets_configured"
    And the result target should be null

  Scenario: A mosaic whose panels have met their goals ends the session
    Given the MCP client has set its goals to:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 1h                | 1             |
    And the data directory contains these frames:
      | path                                                                             | sidecar |
      | m31--p1/2026-03-18/Light/m31--p1_Luminance_1x1_0001_1h_fpos_1_-10C_aaaaaaa1.fits | absent  |
      | m31--p2/2026-03-18/Light/m31--p2_Luminance_1x1_0001_1h_fpos_1_-10C_bbbbbbb1.fits | absent  |
    When the MCP client calls "get_next_target" with train "main" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the result reason should be "end_of_session"
