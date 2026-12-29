Feature: A target's frames in a growing mosaic
  A single target grown into a mosaic keeps its frame as the mosaic's
  anchor panel, at the target's centre, and rp moves the target's frames
  into that panel's slug, so they count toward the panel (rp.md
  § Mosaics). The `mosaic` block names the panel as `anchor`, and
  `numbers` gives each cell's panel number, along each row and then down
  the rows, so a panel keeps its number, its slug and its frames wherever
  its cell falls as the grid grows on any side. A mosaic cleared while no
  panel but its anchor has frames is the single target again, its frames
  moved back.

  `update_target` makes the move. It renames every file the naming
  patterns render for the slug: each frame, its sidecar, and every file
  beside a frame of the same name, such as a plate solver's `.ini` and
  `.wcs`. A rename that fails undoes the others and refuses the write. The
  move is journalled beside the target store, in
  `<store file>.<slug>.move.json`, and one that rp was stopped in is
  settled as rp starts: finished when the store holds the target as the
  move leaves it, undone when it does not.

  A write that would leave a panel's frames to no panel, or to another
  place, is refused, saying which frames and why: a grid without the
  panel's number, one that moves it from its place among the others, a
  new anchor or none, and clearing the block while a panel other than the
  anchor has frames. So is a new panel whose slug already holds frames.
  `add_target` never moves frames, and refuses what would need it.

  These scenarios run the mosaic rig of `target_mosaics.feature`, its
  `main` train mounted at 351.5°.

  Background:
    Given rp is running with a target store, frame naming and a mosaic rig
    And an MCP client connected to rp

  Scenario: A target with frames grown into a mosaic has them counted in its anchor panel
    Given the MCP client has added a target named "M31" at ra_hours 0.712 dec_degrees 41.269
    And the MCP client has set its goals to:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 5m                | 10            |
    And the data directory contains these files:
      | path                                                                     |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.json |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.ini  |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.wcs  |
      | m31/2026-12-20/Light/m31_Red_1x1_0001_5m_fpos_2_-10C_aaaaaaa2.fits       |
      | m33/2026-12-20/Light/m33_Red_1x1_0001_5m_fpos_2_-10C_aaaaaaa3.fits       |
    When the MCP client calls "get_target" for slug "m31"
    Then the fetched target's light_frames should be 2
    When the MCP client sets the mosaic of "m31" to {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    Then the tool call should succeed
    And the data directory should hold exactly these files:
      | path                                                                             |
      | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits |
      | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.json |
      | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.ini  |
      | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.wcs  |
      | m31--p1/2026-12-20/Light/m31--p1_Red_1x1_0001_5m_fpos_2_-10C_aaaaaaa2.fits       |
      | m33/2026-12-20/Light/m33_Red_1x1_0001_5m_fpos_2_-10C_aaaaaaa3.fits               |
    When the MCP client calls "get_target" for slug "m31"
    Then the fetched target's mosaic should be {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    And panel 1 should be the anchor panel, at the target's centre
    And panel 1's light_frames should be 2
    And panel 2's light_frames should be 0
    And panel 1's progress should be exactly:
      | filter    | binning | exposure_duration | good | total | desired_count |
      | Luminance | 1x1     | 5m                | 1    | 1     | 10            |

  Scenario: A grid grown on two sides keeps each panel's number, slug, place and frames
    Given the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    And the data directory contains these files:
      | path                                                                             |
      | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits |
      | m31--p2/2026-12-20/Light/m31--p2_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.fits |
    When the MCP client calls "get_target" for slug "m31"
    Then the panels' places are noted
    When the MCP client sets the mosaic of "m31" to {"train_id": "main", "columns": 1, "rows": 3, "overlap_percent": 15, "numbers": [3, 1, 2], "anchor": 1}
    Then the tool call should succeed
    When the MCP client sets the mosaic of "m31" to {"train_id": "main", "columns": 2, "rows": 3, "overlap_percent": 15, "numbers": [4, 3, 5, 1, 6, 2], "anchor": 1}
    Then the tool call should succeed
    When the MCP client calls "get_target" for slug "m31"
    Then the target's panels should be:
      | number | slug    | display_name |
      | 4      | m31--p4 | M31 P4       |
      | 3      | m31--p3 | M31 P3       |
      | 5      | m31--p5 | M31 P5       |
      | 1      | m31--p1 | M31 P1       |
      | 6      | m31--p6 | M31 P6       |
      | 2      | m31--p2 | M31 P2       |
    And panel 1 should be the anchor panel, at the target's centre
    And the panels noted should lie where they did
    And panel 1's light_frames should be 1
    And panel 2's light_frames should be 1
    And the data directory should hold exactly these files:
      | path                                                                             |
      | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits |
      | m31--p2/2026-12-20/Light/m31--p2_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.fits |

  Scenario: A mosaic cleared to its anchor panel is the single target again, its frames moved back
    Given the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [2, 1], "anchor": 1}
    And the data directory contains these files:
      | path                                                                             |
      | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits |
      | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.json |
    When the MCP client clears the mosaic of "m31"
    Then the tool call should succeed
    And the data directory should hold exactly these files:
      | path                                                                     |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.json |
    When the MCP client calls "get_target" for slug "m31"
    Then the fetched target should be a single frame
    And the fetched target's light_frames should be 1

  # The second frame's `.wcs` cannot take its new name, since a file is
  # there: by then the files before it have been renamed.
  Scenario: A rename that fails leaves every frame where it was and the target unchanged
    Given the MCP client has added a target named "M31" at ra_hours 0.712 dec_degrees 41.269
    And the data directory contains these files:
      | path                                                                            |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits        |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.fits        |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.wcs         |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0002_5m_fpos_1_-10C_aaaaaaa3.fits        |
      | m31--p1/2026-12-20/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.wcs |
    When the MCP client sets the mosaic of "m31" to {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    Then the tool call should return an error
    And the error message should contain "cannot rename `m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.wcs`"
    And the error message should contain "the renames made are undone, and the target is as it was"
    And the data directory should hold exactly these files:
      | path                                                                            |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits        |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.fits        |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.wcs         |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0002_5m_fpos_1_-10C_aaaaaaa3.fits        |
      | m31--p1/2026-12-20/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.wcs |
    When the MCP client calls "get_target" for slug "m31"
    Then the fetched target should be a single frame
    And the fetched target's light_frames should be 3

  Scenario: A move rp was stopped in before it wrote the target is undone as rp starts
    Given the MCP client has added a target named "M31" at ra_hours 0.712 dec_degrees 41.269
    When rp is killed
    And the move of "m31" to the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1} was cut short with these files:
      | from                                                                     | to                                                                               | renamed |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits | yes     |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.json | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.json | yes     |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.fits | m31--p1/2026-12-20/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.fits | no      |
    And rp starts again on the same store
    Then the data directory should hold exactly these files:
      | path                                                                     |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.json |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.fits |
    When the MCP client calls "get_target" for slug "m31"
    Then the fetched target should be a single frame
    And the fetched target's light_frames should be 2

  Scenario: A move rp was stopped in after it wrote the target is finished as rp starts
    Given the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    When rp is killed
    And the move of "m31" to the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1} was cut short with these files:
      | from                                                                     | to                                                                               | renamed |
      | m31/2026-12-19/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits | yes     |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.fits | m31--p1/2026-12-20/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.fits | no      |
    And rp starts again on the same store
    Then the data directory should hold exactly these files:
      | path                                                                             |
      | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits |
      | m31--p1/2026-12-20/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.fits |
    When the MCP client calls "get_target" for slug "m31"
    Then panel 1's light_frames should be 2

  Scenario Outline: A panel that has frames is kept: a grid <case> is refused
    Given the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    And the data directory contains these files:
      | path                                                                             |
      | m31--p2/2026-12-20/Light/m31--p2_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits |
    When the MCP client sets the mosaic of "m31" to <mosaic>
    Then the tool call should return an error
    And the error message should contain "the panels of `m31` have Light frames (m31--p2: 1); <reason>"
    And the error message should contain "make the new framing a new target beside it"
    When the MCP client calls "get_target" for slug "m31"
    Then the fetched target's mosaic should be {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}

    Examples:
      | case                      | mosaic                                                                                                        | reason                                                                 |
      | without its number        | {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 3], "anchor": 1}          | the new grid has no panel 2                                            |
      | that moves it             | {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [2, 1], "anchor": 1}          | the new numbers, columns or rows would move a panel from its place     |
      | that turns row for column | {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}          | the new numbers, columns or rows would move a panel from its place     |
      | without its anchor        | {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2]}                       | a new anchor, or none, would move every panel                          |
      | round another anchor      | {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 2}          | a new anchor, or none, would move every panel                          |

  Scenario: A mosaic is not cleared while a panel other than its anchor has frames
    Given the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    And the data directory contains these files:
      | path                                                                             |
      | m31--p1/2026-12-20/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits |
      | m31--p2/2026-12-20/Light/m31--p2_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.fits |
    When the MCP client clears the mosaic of "m31"
    Then the tool call should return an error
    And the error message should contain "have Light frames (m31--p2: 1); a single frame counts its anchor panel's frames alone"

  Scenario: A new panel does not take the frames a deleted mosaic left under its slug
    Given the MCP client has added a target named "M31" at ra_hours 0.712 dec_degrees 41.269
    And the data directory contains these files:
      | path                                                                             |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits         |
      | m31--p2/2026-12-01/Light/m31--p2_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa2.fits |
    When the MCP client sets the mosaic of "m31" to {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    Then the tool call should return an error
    And the error message should contain "the slugs of `m31`'s panels already hold Light frames (m31--p2: 1)"
    When the MCP client sets the mosaic of "m31" to {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 3], "anchor": 1}
    Then the tool call should succeed

  Scenario: add_target never moves frames, so an add that would need it is refused
    Given the MCP client has added a target named "M31" at ra_hours 0.712 dec_degrees 41.269
    And the data directory contains these files:
      | path                                                                     |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits |
    When the MCP client adds the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    Then the tool call should return an error
    And the error message should contain "change the target's mosaic with update_target"
    And the data directory should hold exactly these files:
      | path                                                                     |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits |
