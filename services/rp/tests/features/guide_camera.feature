@serial
Feature: rp keeps no guard between its captures through the guide camera and the guider's run
  The guider and rp are both Alpaca clients of the guiding train's
  camera, the guide camera, and a camera has one exposure, one settings
  cache and one image slot for all its clients, so a capture of rp's
  through it and a run of the guider's must not overlap. Keeping them
  apart is the holder's (docs/services/rp.md § The guide camera and the
  guider's run): a train lease on the guiding train keeps every other
  workflow's captures and starts of guiding off it, in
  train_lease.feature, and a workflow that captures through the guide
  camera while it guides stops guiding first. rp reads the guider's
  state before no capture, and refuses no capture or start of guiding
  for the camera's sake. A train lease reads no guider.

  The stub guider's camera is the simulator's camera in every scenario
  with a guiding train, so the check of guider_devices_check.feature
  passes before a start. A long exposure holds a capture in flight, and
  a stub guider that settles after a delay holds a start in flight.

  Scenario Outline: A capture through the guide camera goes ahead while the guider is <state>
    Given a running Alpaca simulator
    And a stub guider in state "<state>"
    And the stub guider's camera is the simulator's camera
    And rp is running with guiding train "guide" of a focuser and a camera on the simulator
    And an MCP client connected to rp
    When the MCP client calls "capture" with camera "main-cam" for 200 ms
    Then the tool call should succeed

    Examples:
      | state     |
      | looping   |
      | guiding   |
      | star_lost |

  Scenario: start_guiding goes ahead while a capture through the guide camera is in flight
    Given a running Alpaca simulator
    And a stub guider in state "idle"
    And the stub guider's camera is the simulator's camera
    And a test webhook receiver subscribed to the events "exposure_started, guide_started"
    And rp is running with guiding train "guide" of a focuser and a camera on the simulator
    And an MCP client connected to rp
    When a second MCP client starts a "3s" capture of camera "main-cam" in the background
    And the test webhook receiver has received an "exposure_started" event
    And the MCP client calls "start_guiding" with no arguments
    Then the guider result should contain "state" with value "guiding"
    And the background "capture" call should succeed

  Scenario: A capture through the guide camera goes ahead while a start of guiding is in flight
    Given a running Alpaca simulator
    And a stub guider in state "idle"
    And the stub guider's camera is the simulator's camera
    And the stub guider settles after 3000 ms
    And a test webhook receiver subscribed to the events "exposure_started, guide_started"
    And rp is running with guiding train "guide" of a focuser and a camera on the simulator
    And an MCP client connected to rp
    When a second MCP client starts guiding in the background
    And the test webhook receiver has received a "guide_started" event
    And the MCP client calls "capture" with camera "main-cam" for 200 ms
    Then the tool call should succeed
    And the background "start_guiding" call should succeed

  Scenario Outline: A lease on the guiding train is granted while the guider is <state>, and asks nothing of it
    Given a running Alpaca simulator
    And a stub guider in state "<state>"
    And the stub guider's camera is the simulator's camera
    And rp is running with guiding train "guide" of a focuser and a camera on the simulator
    And an MCP client connected to rp
    When the MCP client calls "acquire_train_lease" for train "guide" with lease id "lease-g"
    Then the train lease call should succeed
    And the stub guider should have received no request other than a read

    Examples:
      | state     |
      | idle      |
      | guiding   |
      | star_lost |
