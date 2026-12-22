@serial
Feature: The planner answers the settings tonight's light frames could be taken at
  `get_night_settings` answers which binnings and camera settings
  tonight's light frames could be taken at, and through which filters,
  grouped as `take_flats` takes them: one group per binning, readout
  mode, gain and offset, with the filters taken at it. A night takes its
  panel flats with one `take_flats` call per group, so it takes flats
  for the lights it can take and for no others.

  The answer is every goal the planner could recommend at some step of
  the night's dark hours, from the call on, in steps of 5 minutes: a
  goal that is incomplete, whose target stands at or above its floor at
  the step and at the end of the goal's exposure from it, which the Moon
  allows, and which the goals the planner takes before it could have
  left free by then: the exposure those goals still need is no more
  than the time the target could have been imaged before the step.

  A setting a goal leaves unset is the one the train's camera holds at
  the call, as `get_camera_info` reads it, `null` for a property the
  camera does not have; an unfiltered frame's filter is the one in the
  train's wheel. The groups at the camera's own settings come last, so
  the flats leave the camera as the call read it. A goal whose unset
  setting cannot be read is in no group, and `unresolved` lists it with
  the reason. A target with no goals is taken at `capture`'s 1x1
  default through the night's fallback filter.

  These scenarios run rp at latitude 51.0786, longitude -0.2944, with
  the imaging train `main` of the simulator's camera and filter wheel
  (slots Luminance, Red, Green, Blue), whose frame names carry the
  camera settings. The simulator's camera has one readout mode,
  `Default`, and implements neither a gain nor an offset. They ask at
  2026-03-20T22:00:00Z, in astronomical night: the dark hours of the
  night of 2026-03-20 run on from there for a little over six hours.

  See docs/services/rp.md § Tonight's Settings.

  Background:
    Given rp is running with an imaging train on the simulator and frame names that carry the camera settings
    And an MCP client connected to rp

  Scenario: Each group holds the filters an incomplete goal takes at its binning and settings
    Given the MCP client has added the always-visible target "Andromeda"
    And the MCP client has set the goals of "andromeda" to the JSON [{"filter": "Luminance", "binning": "1x1", "exposure_duration": "1m", "desired_count": 10, "readout_mode": "Default", "gain": 30, "offset": 10}, {"filter": "Red", "binning": "1x1", "exposure_duration": "1m", "desired_count": 10, "readout_mode": "Default", "gain": 30, "offset": 10}, {"filter": "Blue", "binning": "2x2", "exposure_duration": "1m", "desired_count": 10, "readout_mode": "Default", "gain": 30, "offset": 10}]
    When the MCP client calls "get_night_settings" with train "main" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the night's settings should be the JSON [{"binning": "1x1", "readout_mode": "Default", "gain": 30, "offset": 10, "filters": ["Luminance", "Red"], "targets": ["andromeda"]}, {"binning": "2x2", "readout_mode": "Default", "gain": 30, "offset": 10, "filters": ["Blue"], "targets": ["andromeda"]}]
    And the night's unresolved goals should be the JSON []
    And the night's dark hours should start at "2026-03-20T22:00:00Z"

  # Twenty hours of Luminance are more than the night's dark hours hold,
  # so the planner cannot reach the Red goal behind them tonight.
  Scenario: A goal behind more exposure than the night holds is left out
    Given the MCP client has added the always-visible target "Andromeda"
    And the MCP client has set the goals of "andromeda" to the JSON [{"filter": "Luminance", "binning": "1x1", "exposure_duration": "1h", "desired_count": 20, "readout_mode": "Default", "gain": 30, "offset": 10}, {"filter": "Red", "binning": "1x1", "exposure_duration": "1h", "desired_count": 1, "readout_mode": "Default", "gain": 30, "offset": 10}]
    When the MCP client calls "get_night_settings" with train "main" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the night's settings should be the JSON [{"binning": "1x1", "readout_mode": "Default", "gain": 30, "offset": 10, "filters": ["Luminance"], "targets": ["andromeda"]}]

  Scenario: A goal whose frames are all taken is left out
    Given the MCP client has added the always-visible target "Andromeda"
    And the MCP client has set the goals of "andromeda" to the JSON [{"filter": "Luminance", "binning": "1x1", "exposure_duration": "1m", "desired_count": 1, "readout_mode": "Default", "gain": 30, "offset": 10}, {"filter": "Red", "binning": "1x1", "exposure_duration": "1m", "desired_count": 10, "readout_mode": "Default", "gain": 30, "offset": 10}]
    And the data directory contains these frames:
      | path                                                                                  | sidecar |
      | andromeda/2026-03-19/Light/andromeda_Luminance_1x1_0001_1m_Default_30_10_aaaa0001.fits | absent  |
    When the MCP client calls "get_night_settings" with train "main" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the night's settings should be the JSON [{"binning": "1x1", "readout_mode": "Default", "gain": 30, "offset": 10, "filters": ["Red"], "targets": ["andromeda"]}]

  Scenario: A target that never clears its floor tonight adds nothing
    Given the MCP client has added the never-visible target "Andromeda"
    And the MCP client has set the goals of "andromeda" to the JSON [{"filter": "Luminance", "binning": "1x1", "exposure_duration": "1m", "desired_count": 10, "readout_mode": "Default", "gain": 30, "offset": 10}]
    When the MCP client calls "get_night_settings" with train "main" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the night's settings should be the JSON []

  Scenario: A goal that leaves its camera settings unset takes the camera's own
    Given the MCP client has added the always-visible target "Andromeda"
    And the MCP client has set the goals of "andromeda" to the JSON [{"filter": "Green", "binning": "1x1", "exposure_duration": "1m", "desired_count": 10}]
    When the MCP client calls "get_night_settings" with train "main" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the night's settings should be the JSON [{"binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null, "filters": ["Green"], "targets": ["andromeda"]}]

  # The flats set the camera's settings and nothing puts them back, so the
  # group at the camera's own settings is taken last, whatever the plan
  # order: the night's first frame leaving its settings unset is then
  # taken at the settings its flats were.
  Scenario: The group at the camera's own settings comes last
    Given the MCP client has added the always-visible target "Andromeda"
    And the MCP client has set the goals of "andromeda" to the JSON [{"filter": "Green", "binning": "1x1", "exposure_duration": "1m", "desired_count": 10}, {"filter": "Luminance", "binning": "1x1", "exposure_duration": "1m", "desired_count": 10, "readout_mode": "Default", "gain": 30, "offset": 10}]
    When the MCP client calls "get_night_settings" with train "main" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the night's settings should be the JSON [{"binning": "1x1", "readout_mode": "Default", "gain": 30, "offset": 10, "filters": ["Luminance"], "targets": ["andromeda"]}, {"binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null, "filters": ["Green"], "targets": ["andromeda"]}]

  Scenario: A target with no goals takes the night's fallback filter at the camera's settings
    Given the MCP client has added the always-visible target "Andromeda"
    When the MCP client calls "get_night_settings" with train "main", the fallback exposure "Blue" for "5m", at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the night's settings should be the JSON [{"binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null, "filters": ["Blue"], "targets": ["andromeda"]}]

  Scenario: A target with no goals and no fallback filter takes the filter in the train's wheel
    Given the filter wheel of train "main" holds "Red"
    And the MCP client has added the always-visible target "Andromeda"
    When the MCP client calls "get_night_settings" with train "main", the fallback exposure "" for "5m", at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the night's settings should be the JSON [{"binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null, "filters": ["Red"], "targets": ["andromeda"]}]

  Scenario: A call after the night's dark hours answers no group
    Given the MCP client has added the always-visible target "Andromeda"
    And the MCP client has set the goals of "andromeda" to the JSON [{"filter": "Luminance", "binning": "1x1", "exposure_duration": "1m", "desired_count": 10, "readout_mode": "Default", "gain": 30, "offset": 10}]
    When the MCP client calls "get_night_settings" with train "main" at time "2026-03-21T08:00:00Z"
    Then the tool call should succeed
    And the night's settings should be the JSON []
    And the night's dark hours should be null

  Scenario: An unknown train is an error
    When the MCP client calls "get_night_settings" with train "nowhere" at time "2026-03-20T22:00:00Z"
    Then the tool call should return an error
    And the error message should contain "unknown train_id `nowhere`"

  Scenario: A goal whose unset setting cannot be read is unresolved
    Given the camera of train "main" is disconnected
    And the MCP client has added the always-visible target "Andromeda"
    And the MCP client has set the goals of "andromeda" to the JSON [{"filter": "Green", "binning": "1x1", "exposure_duration": "1m", "desired_count": 10}]
    When the MCP client calls "get_night_settings" with train "main" at time "2026-03-20T22:00:00Z"
    Then the tool call should succeed
    And the night's settings should be the JSON []
    And the night's unresolved goals should be the JSON [{"target": "andromeda", "filter": "Green", "binning": "1x1", "reason": "camera not connected: main-cam"}]
