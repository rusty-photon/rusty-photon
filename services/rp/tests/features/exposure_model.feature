@serial
Feature: The published exposure model
  The exposure-model provider publishes what a frame collects with
  publish_exposure_model, and rp keeps the publication in a file of its own
  under its data directory, so that what reads it needs no provider and a
  restart of rp loses nothing (rp.md § Published Exposure Model).

  A publication replaces the one before it, whole. One fitted before the
  stored one is refused, and so is one more than 5 minutes ahead of rp's
  clock, which would shut out every later one. get_exposure_model reads the
  stored publication, and says of each camera entry whether rp uses it: the
  entry's unique_id is one a configured camera reports, and the driver
  version is the one that camera reports.

  Beside the camera's modes a publication holds the sky: per filter how much
  moonlight adds, how much the air dims it and how fast the dark sky brightens
  toward the horizon, and the dark level of a target, or the typical one, in a
  filter and mode.

  Background:
    Given a running Alpaca simulator
    And rp's data_directory is pinned to a fresh tempdir
    And rp is running with a camera on the simulator
    And an MCP client connected to rp

  Scenario: Nothing is published on a fresh install
    When the MCP client calls "get_exposure_model" with the JSON {}
    Then the tool call should succeed
    And the tool result at "/published" should be the JSON false
    And the tool result at "/fitted_at" should be the JSON null
    And the tool result at "/camera_modes" should be the JSON []

  Scenario: The camera's identity reads beside its capabilities
    When the MCP client calls "get_camera_info" with the JSON {"camera_id": "main-cam"}
    Then the tool result names the simulator camera's unique_id and driver_version

  Scenario: A publication is stored and survives a restart of rp
    When the exposure model fitted at "2026-01-02T10:00:00Z" is published for the simulator's camera
    Then the tool call should succeed
    And the tool result at "/camera_modes" should be the JSON 1
    When rp is restarted
    And the MCP client calls "get_exposure_model" with the JSON {}
    Then the tool result at "/published" should be the JSON true
    And the tool result at "/fitted_at" should be the JSON "2026-01-02T10:00:00Z"
    And the tool result at "/camera_modes/0/camera_id" should be the JSON "main-cam"
    And the tool result at "/camera_modes/0/applies" should be the JSON true

  Scenario: A later publication replaces the whole of the one before
    When the exposure model fitted at "2026-01-02T10:00:00Z" is published for the simulator's camera
    And the MCP client calls "publish_exposure_model" with the JSON {"fitted_at": "2026-01-02T11:00:00Z", "camera_modes": []}
    Then the tool call should succeed
    When the MCP client calls "get_exposure_model" with the JSON {}
    Then the tool result at "/fitted_at" should be the JSON "2026-01-02T11:00:00Z"
    And the tool result at "/camera_modes" should be the JSON []

  Scenario: A publication fitted before the stored one is refused and the stored one is kept
    When the exposure model fitted at "2026-01-02T10:00:00Z" is published for the simulator's camera
    And the MCP client calls "publish_exposure_model" with the JSON {"fitted_at": "2026-01-02T09:00:00Z", "camera_modes": []}
    Then the tool call should return an error
    And the error message should contain "is older than the stored one"
    When the MCP client calls "get_exposure_model" with the JSON {}
    Then the tool result at "/camera_modes/0/applies" should be the JSON true

  Scenario: A publication from the future is refused
    When the MCP client calls "publish_exposure_model" with the JSON {"fitted_at": "2999-01-01T00:00:00Z", "camera_modes": []}
    Then the tool call should return an error
    And the error message should contain "ahead of rp's clock"

  Scenario: An entry of a camera rp does not have does not apply
    When the exposure model is published for a camera "not-in-the-roster"
    Then the tool call should succeed
    When the MCP client calls "get_exposure_model" with the JSON {}
    Then the tool result at "/camera_modes/0/camera_id" should be the JSON null
    And the tool result at "/camera_modes/0/applies" should be the JSON false
    And the tool result at "/camera_modes/0/reason" should be the JSON "no configured camera reports this unique_id"

  Scenario: An entry measured with another driver version does not apply
    When the exposure model is published for the simulator's camera with driver version "0.0.0-other"
    Then the tool call should succeed
    When the MCP client calls "get_exposure_model" with the JSON {}
    Then the tool result at "/camera_modes/0/camera_id" should be the JSON "main-cam"
    And the tool result at "/camera_modes/0/applies" should be the JSON false

  # The sky sections (rp.md § Published Exposure Model, The sky a camera has).
  # The driver version is no part of the match: the figures are in electrons.
  Scenario: The sky of a camera is stored and applies whatever its driver version
    When the sky of filters "L" and "Ha" is published for the simulator's camera
    Then the tool call should succeed
    And the tool result at "/sky_filters" should be the JSON 2
    And the tool result at "/typical_dark_levels" should be the JSON 1
    And the tool result at "/target_dark_levels" should be the JSON 1
    And the tool result at "/target_highlights" should be the JSON 2
    When rp is restarted
    And the MCP client calls "get_exposure_model" with the JSON {}
    Then the tool result at "/sky_filters/1/filter" should be the JSON "Ha"
    And the tool result at "/sky_filters/1/scale_e_per_s_per_nl" should be the JSON 0.0002
    And the tool result at "/sky_filters/1/extinction_mag_per_airmass" should be the JSON 0.061
    And the tool result at "/sky_filters/1/airmass_term" should be the JSON 0.37
    And the tool result at "/sky_filters/1/camera_id" should be the JSON "main-cam"
    And the tool result at "/sky_filters/1/applies" should be the JSON true
    And the tool result at "/typical_dark_levels/0/rate_e_per_s" should be the JSON 0.017
    And the tool result at "/target_dark_levels/0/target" should be the JSON "vdb-34"
    And the tool result at "/target_dark_levels/0/applies" should be the JSON true
    And the tool result at "/target_highlights/0/target" should be the JSON "vdb-34"
    And the tool result at "/target_highlights/0/basis" should be the JSON "measured"
    And the tool result at "/target_highlights/0/peak_e_per_s" should be the JSON 0.4
    And the tool result at "/target_highlights/0/frames" should be the JSON 41
    And the tool result at "/target_highlights/1/basis" should be the JSON "catalogue"
    And the tool result at "/target_highlights/1/applies" should be the JSON true

  Scenario Outline: A sky that says one thing twice, or of a filter it does not hold, is refused
    When the MCP client calls "publish_exposure_model" with the JSON <document>
    Then the tool call should return an error
    And the error message should contain "<message>"

    Examples:
      | document | message |
      | {"fitted_at": "2026-01-02T10:00:00Z", "sky_filters": [{"unique_id": "c", "filter": "L", "scale_e_per_s_per_nl": 0.01, "extinction_mag_per_airmass": 0.06, "airmass_term": 0.4, "frames": 9, "moonlit_frames": 3, "fitted_at": "2026-01-02T09:00:00Z"}, {"unique_id": "c", "filter": "L", "scale_e_per_s_per_nl": 0.02, "extinction_mag_per_airmass": 0.06, "airmass_term": 0.4, "frames": 9, "moonlit_frames": 3, "fitted_at": "2026-01-02T09:00:00Z"}]} | sky_filters[1] repeats |
      | {"fitted_at": "2026-01-02T10:00:00Z", "typical_dark_levels": [{"unique_id": "c", "filter": "L", "readout_mode": null, "gain": 0, "offset": 0, "binning": "1x1", "rate_e_per_s": 0.6, "targets": 2}]} | has no sky_filters entry |

  Scenario: A sky of a camera rp does not have does not apply
    When the MCP client calls "publish_exposure_model" with the JSON {"fitted_at": "2026-01-02T10:00:00Z", "sky_filters": [{"unique_id": "not-in-the-roster", "filter": "L", "scale_e_per_s_per_nl": null, "extinction_mag_per_airmass": 0.06, "airmass_term": 0.4, "frames": 9, "moonlit_frames": 0, "fitted_at": "2026-01-02T09:00:00Z"}]}
    Then the tool call should succeed
    When the MCP client calls "get_exposure_model" with the JSON {}
    Then the tool result at "/sky_filters/0/applies" should be the JSON false
    And the tool result at "/sky_filters/0/reason" should be the JSON "no configured camera reports this unique_id"
