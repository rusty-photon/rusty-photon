@serial
Feature: rp lists what it recorded of the light frames it has taken
  `list_frames` answers, for one train, what the exposure document beside
  each of its Light frames records: the frame's night, when its exposure
  began, how long it was, its target, filter, binning and camera settings,
  where the mount pointed and at what airmass, the site, the sky
  temperature, whether the plate solver found its solution, the solution's
  centre in degrees and its offset from the target in arcseconds, and the
  `guiding` block, the `image_analysis` section and the `grading` section
  as they stand. A field the document does not hold is null. It moves
  nothing.

  The answer holds whole nights, the earliest first. It breaks off after the
  night that reaches `limit` frames, and `next_night` then names the night
  to go on from. A frame's night is the night date of its directory.

  These scenarios run rp with train `main` of the simulator's camera and
  filter wheel, the documented naming templates, and a site in Seattle.

  See docs/services/rp.md § Frame Records.

  Background:
    Given rp is running with a capture rig, naming templates and a data directory of its own
    And an MCP client connected to rp

  Scenario: A frame's record holds what its exposure document says
    Given the data directory holds a frame at "vdb-34/2026-03-20/Light/vdb-34_Red_1x1_0001_5m_fpos_1_-10C_aaaa0001.fits" with this exposure document:
      """
      {
        "id": "doc-1", "frame_type": "Light", "train_id": "main",
        "exposure_started_at": "2026-03-21T05:00:00.412+00:00", "duration": "5m",
        "binning": "1x1", "filter": "Red",
        "readout_mode": 1, "readout_mode_name": "High Gain Mode 16BIT", "gain": 56, "offset": 30,
        "target": { "slug": "vdb-34", "display_name": "vdB 34", "ra_hours": 5.68, "dec_degrees": -2.6 },
        "pointing": { "ra_hours": 5.7, "dec_degrees": -2.5 }, "airmass": 1.25,
        "guiding": { "guided_throughout": true, "relative_flux": 0.875, "relative_flux_frames": 8, "selection": { "epoch": "run-1", "selections": 3 } },
        "site": { "latitude_degrees": 47.6062, "longitude_degrees": -122.3321 },
        "observing_conditions": [ { "id": "power-box", "temperature_c": 4.0 }, { "id": "weather", "sky_temperature_c": -31.5 } ],
        "sections": {
          "image_analysis": { "background_mean": 502.4, "star_count": 5120 },
          "frame_solve": { "offset_arcsec": 33.1 },
          "wcs": { "ra_center": 85.5, "dec_center": -2.5 },
          "grading": { "transparency": 0.87 }
        }
      }
      """
    When the MCP client calls "list_frames" with the JSON {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/next_night" should be the JSON null
    And the tool result at "/frames" should be the JSON [{"document_id": "doc-1", "night": "2026-03-20", "exposure_started_at": "2026-03-21T05:00:00.412Z", "exposure_secs": 300.0, "target": {"slug": "vdb-34", "ra_hours": 5.68, "dec_degrees": -2.6}, "filter": "Red", "binning": "1x1", "readout_mode": 1, "readout_mode_name": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "pointing": {"ra_hours": 5.7, "dec_degrees": -2.5}, "airmass": 1.25, "site": {"latitude_degrees": 47.6062, "longitude_degrees": -122.3321}, "sky_temperature_c": -31.5, "solved": true, "solution": {"ra_degrees": 85.5, "dec_degrees": -2.5, "offset_arcsec": 33.1}, "guiding": {"guided_throughout": true, "relative_flux": 0.875, "relative_flux_frames": 8, "selection": {"epoch": "run-1", "selections": 3}}, "image_analysis": {"background_mean": 502.4, "star_count": 5120}, "grading": {"transparency": 0.87}}]

  Scenario: A frame rp has just taken is listed without what was not read of it
    Given the MCP client has added a target named "M31" at ra_hours 0.7123 dec_degrees 41.2688
    And the filter wheel of train "main" holds "Red"
    And the MCP client has captured a Light frame of "m31" through train "main"
    When the MCP client calls "list_frames" with the JSON {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/frames" should hold 1 entry
    And the tool result at "/frames/0/filter" should be the JSON "Red"
    And the tool result at "/frames/0/exposure_secs" should be the JSON 0.1
    And the tool result at "/frames/0/target" should be the JSON {"slug": "m31", "ra_hours": 0.7123, "dec_degrees": 41.2688}
    And the tool result at "/frames/0/sky_temperature_c" should be the JSON null
    And the tool result at "/frames/0/solved" should be the JSON null
    And the tool result at "/frames/0/solution" should be the JSON null
    And the tool result at "/frames/0/guiding" should be the JSON null
    And the tool result at "/frames/0/image_analysis" should be the JSON null
    And the tool result at "/frames/0/grading" should be the JSON null

  Scenario: Only the train's Light frames are listed
    Given the data directory holds these frames with their exposure documents:
      | path                                                                        | frame_type | train | started              | binning | filter    | readout_mode | gain | offset |
      | m31/2026-03-20/Light/m31_Red_1x1_0001_5m_fpos_1_-10C_aaaa0001.fits          | Light      | main  | 2026-03-21T05:00:00Z | 1x1     | Red       | DSO          | 30   | 10     |
      | m31/2026-03-20/Light/m31_Red_1x1_0002_5m_fpos_1_-10C_aaaa0002.fits          | Light      | guide | 2026-03-21T05:10:00Z | 1x1     | Red       | DSO          | 30   | 10     |
      | flat/2026-03-20/Flat/flat_Red_1x1_0001_2s_fpos_1_-10C_aaaa0003.fits         | Flat       | main  | 2026-03-21T14:00:00Z | 1x1     | Red       | DSO          | 30   | 10     |
    When the MCP client calls "list_frames" with the JSON {"train_id": "main"}
    Then the tool result at "/frames" should hold 1 entry
    And the tool result at "/frames/0/exposure_started_at" should be the JSON "2026-03-21T05:00:00Z"

  Scenario: The list breaks off at the end of a night and goes on from the next
    Given the data directory holds these frames with their exposure documents:
      | path                                                                        | frame_type | train | started              | binning | filter    | readout_mode | gain | offset |
      | m42/2026-03-21/Light/m42_Red_1x1_0001_5m_fpos_1_-10C_aaaa0004.fits          | Light      | main  | 2026-03-22T05:00:00Z | 1x1     | Red       | DSO          | 30   | 10     |
      | m31/2026-03-20/Light/m31_Red_1x1_0002_5m_fpos_1_-10C_aaaa0003.fits          | Light      | main  | 2026-03-21T06:00:00Z | 1x1     | Red       | DSO          | 30   | 10     |
      | m42/2026-03-20/Light/m42_Red_1x1_0001_5m_fpos_1_-10C_aaaa0002.fits          | Light      | main  | 2026-03-21T05:30:00Z | 1x1     | Red       | DSO          | 30   | 10     |
      | m31/2026-03-19/Light/m31_Red_1x1_0001_5m_fpos_1_-10C_aaaa0001.fits          | Light      | main  | 2026-03-20T05:00:00Z | 1x1     | Red       | DSO          | 30   | 10     |
    When the MCP client calls "list_frames" with the JSON {"train_id": "main", "limit": 2}
    Then the tool result at "/frames" should hold 3 entries
    And the tool result at "/frames/0/night" should be the JSON "2026-03-19"
    And the tool result at "/frames/1/exposure_started_at" should be the JSON "2026-03-21T05:30:00Z"
    And the tool result at "/frames/2/exposure_started_at" should be the JSON "2026-03-21T06:00:00Z"
    And the tool result at "/next_night" should be the JSON "2026-03-21"
    When the MCP client calls "list_frames" with the JSON {"train_id": "main", "first_night": "2026-03-21", "limit": 2}
    Then the tool result at "/frames" should hold 1 entry
    And the tool result at "/next_night" should be the JSON null

  Scenario: A list of some nights leaves the others out
    Given the data directory holds these frames with their exposure documents:
      | path                                                                        | frame_type | train | started              | binning | filter    | readout_mode | gain | offset |
      | m31/2026-03-19/Light/m31_Red_1x1_0001_5m_fpos_1_-10C_aaaa0001.fits          | Light      | main  | 2026-03-20T05:00:00Z | 1x1     | Red       | DSO          | 30   | 10     |
      | m31/2026-03-20/Light/m31_Red_1x1_0002_5m_fpos_1_-10C_aaaa0002.fits          | Light      | main  | 2026-03-21T05:00:00Z | 1x1     | Red       | DSO          | 30   | 10     |
      | m31/2026-03-21/Light/m31_Red_1x1_0003_5m_fpos_1_-10C_aaaa0003.fits          | Light      | main  | 2026-03-22T05:00:00Z | 1x1     | Red       | DSO          | 30   | 10     |
    When the MCP client calls "list_frames" with the JSON {"train_id": "main", "first_night": "2026-03-20", "last_night": "2026-03-20"}
    Then the tool result at "/frames" should hold 1 entry
    And the tool result at "/frames/0/night" should be the JSON "2026-03-20"

  Scenario Outline: A request rp cannot answer is refused
    When the MCP client calls "list_frames" with the JSON <arguments>
    Then the tool call should return an error
    And the error message should contain "<message>"

    Examples:
      | arguments                                                | message                              |
      | {"train_id": "nowhere"}                                  | unknown train_id `nowhere`           |
      | {"train_id": "main", "first_night": "yesterday"}         | is not a YYYY-MM-DD night date       |
      | {"train_id": "main", "limit": 0}                         | limit must be 1 to 5000              |
