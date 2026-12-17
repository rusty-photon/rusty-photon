@serial
Feature: The camera and its connection
  The camera's connection is rp's. pier-cam reads Connected every
  camera_poll and before every exposure, and never writes it. At night a
  camera that reads not connected, or whose server does not answer, puts
  the loop in "waiting_for_camera" until it reads connected again; a
  camera that drops in the middle of an exposure costs that frame. On the
  first read that finds the camera connected, and whenever it comes back,
  pier-cam reads its static properties and its UniqueID from its server's
  device list, which GET /api/status reports beside its connection as
  camera.connected and camera.unique_id.

  Scenario: At night a camera that reads not connected leaves the loop waiting, and pier-cam never connects it
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is not connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam's state becomes "waiting_for_camera"
    And GET /api/status reports camera.connected false
    And OmniSim's camera reads Connected false for 10 seconds

  Scenario: At night a camera whose server does not answer leaves the loop waiting
    Given rp is running at a site whose dusk has passed
    And the camera's server does not answer
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam's state becomes "waiting_for_camera"
    And GET /api/status reports camera.connected false

  Scenario: A camera disconnected in the night pauses the loop, and its reconnection resumes it
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    And pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    And pier-cam's state becomes "recording"
    When OmniSim's camera is disconnected
    Then pier-cam's state becomes "waiting_for_camera"
    And pier-cam takes no frame for 10 seconds
    When OmniSim's camera is connected again
    Then pier-cam's state becomes "recording"
    And pier-cam takes at least 2 more frames tonight

  Scenario: GET /api/status reports the camera's UniqueID from its server's device list
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam's state becomes "recording"
    And GET /api/status reports camera.connected true
    And GET /api/status reports camera.unique_id as the UniqueID OmniSim lists for its camera 0
