@serial @wip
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
