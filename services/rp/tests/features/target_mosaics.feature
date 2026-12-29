Feature: Target mosaics
  A target can be a mosaic: a grid of panels around its centre, each a
  frame of one imaging train, that together cover a field wider than the
  train's (rp.md § Mosaics). The target carries the grid as its `mosaic`
  block, `{train_id, columns, rows, overlap_percent}`, and rp derives the
  panels from it each time it reads the target, from the target's centre
  and the train's field and angle. Panel 1 is the top-left panel as the
  grid is drawn north up and east left; the numbers run along each row
  and on down the rows, unless the block's `numbers` give each cell its
  own, and the grid is centred on the target, unless its `anchor` names
  the panel that stands there. One set of goals serves every panel.

  A panel's slug is its target's slug, `--p` and its number
  (`m31--p1`), and its display name the target's with ` P` and its
  number. The slug is the panel's `{target}` on disk, so each panel's
  frames, and its progress, are its own. The shape is reserved: a target
  whose name derives a slug ending in `--p` and digits takes a suffixed
  slug instead.

  `add_target` and `update_target` take `mosaic`, and `update_target`'s
  explicit `null` makes a mosaic a single frame again. The train must be
  an imaging train whose field rp knows; `columns` and `rows` are 1 to 8,
  not both 1; `overlap_percent` is 0 to 50; `numbers` holds a different
  number from 1 for each cell, and `anchor` is one of them. Since a
  panel's frames are counted by its slug, a target with Light frames
  under its own slug is not made a mosaic without an anchor panel, whose
  slug they would move into; how a grid grows round the panels that have
  frames is `target_mosaic_growth.feature`'s. A new overlap and a new
  centre are accepted.

  `get_target` and `list_targets` report a mosaic's `panels`, each with
  its number, slug, display name, centre, progress and Light frames, and the target's
  own `progress` is the mosaic's: per goal, `desired_count` times the
  panels, and `good` summed over them with each panel's capped at the
  goal's `desired_count`.

  These scenarios run rp with the documented naming patterns and two
  imaging trains: `main`, a 9576 × 6384 sensor of 3.76 µm at 530 mm, a
  field of 3.89° × 2.59°, its camera mounted at 351.5°; and `wide`, whose
  camera's geometry rp does not know. A mosaic of a guiding train is
  refused too, naming the train.

  Background:
    Given rp is running with a target store, frame naming and a mosaic rig
    And an MCP client connected to rp

  # `main`'s camera is mounted at 351.5°, so the frame's top, and a
  # 1 × 2 grid's first panel, lie at 351.5° from the centre.
  Scenario: A mosaic added to the store reports its panels in panel order
    When the MCP client adds the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    And the MCP client calls "get_target" for slug "m31"
    Then the tool call should succeed
    And the fetched target's mosaic should be {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    And the target's panels should be:
      | number | slug    | display_name |
      | 1      | m31--p1 | M31 P1       |
      | 2      | m31--p2 | M31 P2       |
    And panel 1 should lie at position angle 351.5 from the target's centre, and panel 2 at 171.5

  Scenario: list_targets reports a mosaic's panels beside a single target
    Given the MCP client has added a target named "M33" at ra_hours 1.564 dec_degrees 30.66
    When the MCP client adds the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 2, "rows": 2, "overlap_percent": 10}
    And the MCP client calls "list_targets"
    Then the tool call should succeed
    And the listed target "m31" should have 4 panels
    And the listed target "m33" should have no panels

  Scenario: update_target makes a single target a mosaic, and null makes it a single frame again
    Given the MCP client has added a target named "M31" at ra_hours 0.712 dec_degrees 41.269
    When the MCP client sets the mosaic of "m31" to {"train_id": "main", "columns": 3, "rows": 1, "overlap_percent": 20}
    Then the tool call should succeed
    When the MCP client calls "get_target" for slug "m31"
    Then the target's panels should be:
      | number | slug    | display_name |
      | 1      | m31--p1 | M31 P1       |
      | 2      | m31--p2 | M31 P2       |
      | 3      | m31--p3 | M31 P3       |
    When the MCP client clears the mosaic of "m31"
    Then the tool call should succeed
    When the MCP client calls "get_target" for slug "m31"
    Then the fetched target should be a single frame

  Scenario Outline: A mosaic block <case> is refused naming the field
    When the MCP client adds the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic <mosaic>
    Then the tool call should return an error
    And the error message should contain "<message>"

    Examples:
      | case                        | mosaic                                                                | message                                     |
      | with too many columns       | {"train_id": "main", "columns": 9, "rows": 1, "overlap_percent": 15}  | mosaic.columns: must be 1 to 8; got 9       |
      | with no rows                | {"train_id": "main", "columns": 2, "rows": 0, "overlap_percent": 15}  | mosaic.rows: must be 1 to 8; got 0          |
      | of a single panel           | {"train_id": "main", "columns": 1, "rows": 1, "overlap_percent": 15}  | mosaic.rows: a 1 × 1 grid is a single frame |
      | overlapping too much        | {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 60}  | mosaic.overlap_percent: must be 0 to 50     |
      | with a cell unnumbered      | {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [1]}                 | mosaic.numbers: numbers must hold a number for each |
      | with two cells of a number  | {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [3, 3]}              | mosaic.numbers: numbers must each be a different one; 3 |
      | with a cell numbered 0      | {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [0, 1]}              | mosaic.numbers: must be 1 to 65535; got 0   |
      | anchored on no panel of its | {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [4, 7], "anchor": 1} | mosaic.anchor: anchor must be one of the grid's panel numbers; got 1 |
      | of an unknown train         | {"train_id": "nope", "columns": 2, "rows": 1, "overlap_percent": 15}  | `nope` is not an optical train              |
      | of a train of unknown field | {"train_id": "wide", "columns": 2, "rows": 1, "overlap_percent": 15}  | the field of `wide` is not known            |

  Scenario: A target with Light frames under its own slug cannot become a mosaic without an anchor panel
    Given the MCP client has added a target named "M31" at ra_hours 0.712 dec_degrees 41.269
    And the data directory contains these frames:
      | path                                                                     | sidecar |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits | absent  |
    When the MCP client sets the mosaic of "m31" to {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    Then the tool call should return an error
    And the error message should contain "`m31` has 1 Light frames under its own slug"
    When the MCP client calls "get_target" for slug "m31"
    Then the fetched target should be a single frame

  # The grid lies round the target's centre, which the write can move, so a
  # row added on the top reads like one added at the bottom unless `numbers`
  # say which cell panel 2 has.
  Scenario: A mosaic without an anchor whose panel has frames is not cleared, and takes a new row only with its numbers
    Given the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    And the data directory contains these frames:
      | path                                                                                 | sidecar |
      | m31--p2/2026-12-20/Light/m31--p2_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits     | absent  |
    When the MCP client clears the mosaic of "m31"
    Then the tool call should return an error
    And the error message should contain "the panels of `m31` have Light frames (m31--p2: 1); a single frame counts no panel's frames"
    When the MCP client sets the mosaic of "m31" to {"train_id": "main", "columns": 1, "rows": 3, "overlap_percent": 15}
    Then the tool call should return an error
    And the error message should contain "a grid of other columns or rows without numbers does not say which cell each panel has"
    And the error message should contain "make the new framing a new target beside it"
    When the MCP client sets the mosaic of "m31" to {"train_id": "main", "columns": 1, "rows": 3, "overlap_percent": 30, "numbers": [3, 1, 2]}
    Then the tool call should succeed

  Scenario: Each panel's frames are its own, and the mosaic's progress sums its panels
    Given the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    And the MCP client has set its goals to:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 5m                | 2             |
    And the data directory contains these frames:
      | path                                                                             | sidecar |
      | m31--p1/2026-12-19/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits | absent  |
      | m31--p1/2026-12-20/Light/m31--p1_Luminance_1x1_0002_5m_fpos_1_-10C_aaaaaaa2.fits | absent  |
      | m31--p1/2026-12-20/Light/m31--p1_Luminance_1x1_0003_5m_fpos_1_-10C_aaaaaaa3.fits | absent  |
      | m31--p2/2026-12-20/Light/m31--p2_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa4.fits | absent  |
      | m31/2026-12-20/Light/m31_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa5.fits         | absent  |
    When the MCP client calls "get_target" for slug "m31"
    Then the tool call should succeed
    And the reported progress should be exactly:
      | filter    | binning | exposure_duration | good | total | desired_count |
      | Luminance | 1x1     | 5m                | 3    | 4     | 4             |
    And panel 1's progress should be exactly:
      | filter    | binning | exposure_duration | good | total | desired_count |
      | Luminance | 1x1     | 5m                | 3    | 3     | 2             |
    And panel 2's progress should be exactly:
      | filter    | binning | exposure_duration | good | total | desired_count |
      | Luminance | 1x1     | 5m                | 1    | 1     | 2             |

  Scenario: get_session_progress lists each panel of an active mosaic by its slug
    Given the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    And the MCP client has set its goals to:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 5m                | 2             |
    And the data directory contains these frames:
      | path                                                                             | sidecar |
      | m31--p2/2026-12-20/Light/m31--p2_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits | absent  |
    When the MCP client calls "get_session_progress"
    Then the tool call should succeed
    And the progress for target "m31--p2" should be exactly:
      | filter    | binning | exposure_duration | good | total | desired_count |
      | Luminance | 1x1     | 5m                | 1    | 1     | 2             |
    And the progress for target "m31" should be exactly:
      | filter    | binning | exposure_duration | good | total | desired_count |
      | Luminance | 1x1     | 5m                | 1    | 1     | 4             |

  Scenario: record_exposure reads a panel's progress by its slug
    Given the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    And the MCP client has set its goals to:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 5m                | 2             |
    And the data directory contains these frames:
      | path                                                                             | sidecar |
      | m31--p1/2026-12-20/Light/m31--p1_Luminance_1x1_0001_5m_fpos_1_-10C_aaaaaaa1.fits | absent  |
    When the MCP client calls "record_exposure" for target "m31--p1" filter "Luminance"
    Then the tool call should succeed
    And the reported progress should be exactly:
      | filter    | binning | exposure_duration | good | total | desired_count |
      | Luminance | 1x1     | 5m                | 1    | 1     | 2             |
    When the MCP client calls "record_exposure" for target "m31--p3" filter "Luminance"
    Then the tool call should return an error
    And the error message should contain "unknown target `m31--p3`"

  Scenario: A panel has no row of its own, so get_target names its mosaic
    Given the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    When the MCP client calls "get_target" for slug "m31--p1"
    Then the tool call should return an error
    And the error message should contain "for panel 1 of the mosaic `m31` pass the mosaic's slug"

  Scenario: A panel has no row of its own, so set_goals names its mosaic
    Given the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    When the MCP client calls "set_goals" for slug "m31--p1" with goals:
      | filter    | binning | exposure_duration | desired_count |
      | Luminance | 1x1     | 5m                | 10            |
    Then the tool call should return an error
    And the error message should contain "for panel 1 of the mosaic `m31` pass the mosaic's slug"

  Scenario: A panel has no row of its own, so delete_target names its mosaic
    Given the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    When the MCP client calls "delete_target" for slug "m31--p2"
    Then the tool call should return an error
    And the error message should contain "for panel 2 of the mosaic `m31` pass the mosaic's slug"

  Scenario: A name that derives a panel's slug takes a suffixed slug
    When the MCP client adds the target "M31--p1" at ra_hours 0.712 dec_degrees 41.269
    Then the tool call should succeed
    And the target slug should be "m31--p1-2"
