@serial
Feature: rp answers the flats tonight's light frames still need
  `get_flats_needed` answers which flats tonight's light frames still
  need, read from their exposure documents: the binnings and camera
  settings the train's Light frames of tonight were taken at, and the
  filters they were taken through, less every light that `count` Flat
  frames of tonight on the same train cover at the same binning, readout
  mode, gain, offset, filter and rotator angle. The answer is grouped as
  `take_flats` takes it, one group per binning, readout mode, gain,
  offset and rotator angle, in the order of the groups' first lights.
  A night takes its panel flats at each session's end with one
  `take_flats` call per group, turning the rotator to the group's angle
  first, so a second session after a spell takes flats only for what
  the first session's flats do not cover. On a train without a sole
  rotator, as these scenarios', a group's rotator angle is null.

  Tonight is the night the call names, as the night schedule names the
  night a session belongs to, or else the night the call's time falls
  in, from its local noon to the next. A light whose flat `take_flats` could not be asked for is
  skipped, with the reason: on a train with a sole filter wheel, a
  filter the wheel's configured names do not hold, or none at all.

  These scenarios run rp with train `main` of the simulator's camera and
  filter wheel (slots Luminance, Red, Green, Blue), the documented
  naming templates, and a site in Seattle. They ask at
  2026-03-21T15:00:00Z, the morning after the night of 2026-03-20.

  See docs/services/rp.md § Tonight's Flats.

  Background:
    Given rp is running with a capture rig, naming templates and a data directory of its own
    And an MCP client connected to rp

  Scenario: Each group holds the filters tonight's lights were taken through at its settings
    Given the data directory holds these frames with their exposure documents:
      | path                                                                        | frame_type | train | started              | binning | filter    | readout_mode | gain | offset |
      | m31/2026-03-20/Light/m31_Luminance_1x1_0001_5m_fpos_0_-10C_aaaa0001.fits    | Light      | main  | 2026-03-21T05:00:00Z | 1x1     | Luminance | DSO          | 30   | 10     |
      | m31/2026-03-20/Light/m31_Red_1x1_0001_5m_fpos_1_-10C_aaaa0002.fits          | Light      | main  | 2026-03-21T05:10:00Z | 1x1     | Red       | DSO          | 30   | 10     |
      | m42/2026-03-20/Light/m42_Blue_2x2_0001_5m_fpos_3_-10C_aaaa0003.fits         | Light      | main  | 2026-03-21T05:20:00Z | 2x2     | Blue      | HGM          | 56   | 10     |
      | m31/2026-03-20/Light/m31_Luminance_1x1_0002_5m_fpos_0_-10C_aaaa0004.fits    | Light      | main  | 2026-03-21T05:30:00Z | 1x1     | Luminance | DSO          | 30   | 10     |
    When the MCP client calls "get_flats_needed" with train "main", count 1, at time "2026-03-21T15:00:00Z"
    Then the tool call should succeed
    And the night read should be "2026-03-20"
    And the flats needed should be the JSON [{"binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 10, "rotator_angle_degrees": null, "filters": ["Luminance", "Red"], "lights": 3}, {"binning": "2x2", "readout_mode": "HGM", "gain": 56, "offset": 10, "rotator_angle_degrees": null, "filters": ["Blue"], "lights": 1}]
    And the lights skipped should be the JSON []

  # The first session's end took Luminance flats at DSO gain 30; the
  # Luminance light of the second session needs none, its Red light does.
  Scenario: A light a flat taken tonight covers needs no flat
    Given the data directory holds these frames with their exposure documents:
      | path                                                                        | frame_type | train | started              | binning | filter    | readout_mode | gain | offset |
      | m31/2026-03-20/Light/m31_Luminance_1x1_0001_5m_fpos_0_-10C_aaaa0001.fits    | Light      | main  | 2026-03-21T05:00:00Z | 1x1     | Luminance | DSO          | 30   | 10     |
      | flat/2026-03-20/Flat/flat_Luminance_1x1_0001_2s_fpos_0_-10C_aaaa0002.fits   | Flat       | main  | 2026-03-21T07:00:00Z | 1x1     | Luminance | DSO          | 30   | 10     |
      | m31/2026-03-20/Light/m31_Luminance_1x1_0002_5m_fpos_0_-10C_aaaa0003.fits    | Light      | main  | 2026-03-21T09:00:00Z | 1x1     | Luminance | DSO          | 30   | 10     |
      | m31/2026-03-20/Light/m31_Red_1x1_0001_5m_fpos_1_-10C_aaaa0004.fits          | Light      | main  | 2026-03-21T09:10:00Z | 1x1     | Red       | DSO          | 30   | 10     |
    When the MCP client calls "get_flats_needed" with train "main", count 1, at time "2026-03-21T15:00:00Z"
    Then the tool call should succeed
    And the flats needed should be the JSON [{"binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 10, "rotator_angle_degrees": null, "filters": ["Red"], "lights": 1}]

  # A group a crash cut short left one Luminance flat; a night that takes
  # two flats a filter takes Luminance again.
  Scenario: Fewer flats than the count cover nothing
    Given the data directory holds these frames with their exposure documents:
      | path                                                                        | frame_type | train | started              | binning | filter    | readout_mode | gain | offset |
      | m31/2026-03-20/Light/m31_Luminance_1x1_0001_5m_fpos_0_-10C_aaaa0001.fits    | Light      | main  | 2026-03-21T05:00:00Z | 1x1     | Luminance | DSO          | 30   | 10     |
      | flat/2026-03-20/Flat/flat_Luminance_1x1_0001_2s_fpos_0_-10C_aaaa0002.fits   | Flat       | main  | 2026-03-21T07:00:00Z | 1x1     | Luminance | DSO          | 30   | 10     |
    When the MCP client calls "get_flats_needed" with train "main", count 2, at time "2026-03-21T15:00:00Z"
    Then the tool call should succeed
    And the flats needed should be the JSON [{"binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 10, "rotator_angle_degrees": null, "filters": ["Luminance"], "lights": 1}]

  # 14:00 in Seattle on the 21st, past the noon that starts the night of
  # the 21st: a session's end a restart carried past noon names the night
  # it ended.
  Scenario: The night a call names is the night read
    Given the data directory holds these frames with their exposure documents:
      | path                                                                        | frame_type | train | started              | binning | filter    | readout_mode | gain | offset |
      | m31/2026-03-20/Light/m31_Luminance_1x1_0001_5m_fpos_0_-10C_aaaa0001.fits    | Light      | main  | 2026-03-21T05:00:00Z | 1x1     | Luminance | DSO          | 30   | 10     |
    When the MCP client calls "get_flats_needed" with train "main", count 1, for the night "2026-03-20", at time "2026-03-21T21:00:00Z"
    Then the tool call should succeed
    And the night read should be "2026-03-20"
    And the flats needed should be the JSON [{"binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 10, "rotator_angle_degrees": null, "filters": ["Luminance"], "lights": 1}]

  Scenario: Frames of another night or another train need no flat tonight
    Given the data directory holds these frames with their exposure documents:
      | path                                                                        | frame_type | train | started              | binning | filter    | readout_mode | gain | offset |
      | m31/2026-03-19/Light/m31_Luminance_1x1_0001_5m_fpos_0_-10C_aaaa0001.fits    | Light      | main  | 2026-03-20T05:00:00Z | 1x1     | Luminance | DSO          | 30   | 10     |
      | m31/2026-03-20/Light/m31_Red_1x1_0001_5m_fpos_1_-10C_aaaa0002.fits          | Light      | guide | 2026-03-21T05:00:00Z | 1x1     | Red       | DSO          | 30   | 10     |
    When the MCP client calls "get_flats_needed" with train "main", count 1, at time "2026-03-21T15:00:00Z"
    Then the tool call should succeed
    And the flats needed should be the JSON []

  Scenario: A light whose filter the train's wheel does not have is skipped
    Given the data directory holds these frames with their exposure documents:
      | path                                                                        | frame_type | train | started              | binning | filter    | readout_mode | gain | offset |
      | m31/2026-03-20/Light/m31_Filter6_1x1_0001_5m_fpos_6_-10C_aaaa0001.fits      | Light      | main  | 2026-03-21T05:00:00Z | 1x1     | Filter 6  | DSO          | 30   | 10     |
      | m31/2026-03-20/Light/m31_Red_1x1_0001_5m_fpos_1_-10C_aaaa0002.fits          | Light      | main  | 2026-03-21T05:10:00Z | 1x1     | Red       | DSO          | 30   | 10     |
    When the MCP client calls "get_flats_needed" with train "main", count 1, at time "2026-03-21T15:00:00Z"
    Then the tool call should succeed
    And the flats needed should be the JSON [{"binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 10, "rotator_angle_degrees": null, "filters": ["Red"], "lights": 1}]
    And the lights skipped should be the JSON [{"binning": "1x1", "readout_mode": "DSO", "gain": 30, "offset": 10, "rotator_angle_degrees": null, "filter": "Filter 6", "lights": 1, "reason": "filter \"Filter 6\" is not in the train's filter wheel (Luminance, Red, Green, Blue)"}]

  Scenario: A night with no light needs no flat
    When the MCP client calls "get_flats_needed" with train "main", count 1, at time "2026-03-21T15:00:00Z"
    Then the tool call should succeed
    And the flats needed should be the JSON []
    And the lights skipped should be the JSON []

  # A light rp has just captured is read from the exposure document its
  # capture wrote: the simulator's camera has one readout mode, Default,
  # and neither a gain nor an offset.
  Scenario: A light rp captured tonight needs its flat at what the camera and the wheel held
    Given the MCP client has added a target named "M31" at ra_hours 0.7123 dec_degrees 41.2688
    And the filter wheel of train "main" holds "Red"
    And the MCP client has captured a Light frame of "m31" through train "main"
    When the MCP client calls "get_flats_needed" with train "main", count 1
    Then the tool call should succeed
    And the flats needed should be the JSON [{"binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null, "rotator_angle_degrees": null, "filters": ["Red"], "lights": 1}]

  Scenario: An unknown train is an error
    When the MCP client calls "get_flats_needed" with train "nowhere", count 1, at time "2026-03-21T15:00:00Z"
    Then the tool call should return an error
    And the error message should contain "unknown train_id `nowhere`"
