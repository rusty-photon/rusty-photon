@serial
Feature: The camera and its connection
  The camera's connection is pier-cam's. By night it reads Connected every
  camera_poll and writes true while it reads false; by day it writes false
  once, at dawn or at its start. At night a camera that reads not
  connected, or whose server does not answer, puts the loop in
  "waiting_for_camera" until it reads connected; a camera that drops in
  the middle of an exposure costs that frame. On the first read that finds
  the camera connected, and whenever it comes back, pier-cam reads its
  static properties and its UniqueID from its server's device list, which
  GET /api/status reports beside its connection as camera.connected and
  camera.unique_id.

  Scenario: At night a camera that reads not connected is connected and recorded
    Given pier-cam's site is in the night
    And OmniSim's camera is not connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then OmniSim's camera reads Connected true
    And pier-cam's state becomes "recording"

  Scenario: A start by day disconnects the camera
    Given pier-cam's site is in the morning
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then OmniSim's camera reads Connected false
    And GET /api/status reports camera.connected false

  Scenario: At night a camera whose server does not answer leaves the loop waiting
    Given pier-cam's site is in the night
    And the camera's server does not answer
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam's state becomes "waiting_for_camera"
    And GET /api/status reports camera.connected false

  Scenario: A camera another client disconnects in the night is connected again, and the loop goes on
    Given pier-cam's site is in the night
    And OmniSim's camera is connected
    And pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    And pier-cam's state becomes "recording"
    When OmniSim's camera is disconnected
    Then OmniSim's camera reads Connected true
    And pier-cam takes at least 2 more frames tonight

  Scenario: GET /api/status reports the camera's UniqueID from its server's device list
    Given pier-cam's site is in the night
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam's state becomes "recording"
    And GET /api/status reports camera.connected true
    And GET /api/status reports camera.unique_id as the UniqueID OmniSim lists for its camera 0
