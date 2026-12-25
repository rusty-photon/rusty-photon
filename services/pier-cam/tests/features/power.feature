@serial
Feature: The camera's power
  The power block names one output of a power box's Alpaca Switch, by the
  name the box reports for it. By night pier-cam has that output on: it
  switches it on when it reads off, gives the camera power.settle, has the
  camera's driver service restart, and connects the camera. At dawn, and
  once at a start by day, it disconnects the camera and switches the output
  off, and then leaves the output alone until dusk. It writes no other
  output. A stop leaves the output as it is. GET /api/status reports the
  output as power, "on" or "off", and null without a power block.

  The configured schedule is the operator's standing decision, so a start
  acts on it at once.

  Scenario: A start by night switches the output on, and the camera is recorded
    Given pier-cam's site is in the night
    And OmniSim's camera is not connected
    And OmniSim's output "Power1" is off
    And OmniSim's output "Power2" is off
    When pier-cam is started with its power on the output "Power1"
    Then OmniSim's output "Power1" goes on
    And GET /api/status reports power "on"
    And pier-cam's state becomes "recording"
    And OmniSim's output "Power2" stays off for 2 seconds

  Scenario: A start by day disconnects the camera and switches the output off, and no other
    Given pier-cam's site is in the morning
    And OmniSim's camera is connected
    And OmniSim's output "Power1" is on
    And OmniSim's output "Power2" is on
    When pier-cam is started with its power on the output "Power1"
    Then OmniSim's output "Power1" goes off
    And OmniSim's camera reads Connected false
    And GET /api/status reports power "off"
    And OmniSim's output "Power2" stays on for 2 seconds

  Scenario: Dawn switches the output off once the night's last frame is taken, and the video is made
    Given pier-cam's site is in the night
    And OmniSim's camera is not connected
    And OmniSim's output "Power1" is off
    When pier-cam is started with its power on the output "Power1" and its dawn 30 seconds away
    Then pier-cam has taken at least 2 frames tonight
    And OmniSim's output "Power1" goes off
    And OmniSim's camera reads Connected false
    And the night's video is made

  Scenario: An output switched on by day stays on
    Given pier-cam's site is in the morning
    And OmniSim's camera is not connected
    And OmniSim's output "Power1" is off
    And pier-cam is started with its power on the output "Power1"
    And GET /api/status reports power "off"
    When OmniSim's output "Power1" is switched on
    Then GET /api/status reports power "on"
    And OmniSim's output "Power1" stays on for 5 seconds

  Scenario: An output found off in the night is switched on again
    Given pier-cam's site is in the night
    And OmniSim's camera is not connected
    And OmniSim's output "Power1" is off
    And pier-cam is started with its power on the output "Power1"
    And pier-cam's state becomes "recording"
    When OmniSim's output "Power1" is switched off
    Then OmniSim's output "Power1" goes on
    And pier-cam takes at least 2 more frames tonight

  Scenario: A stop by night leaves the output on
    Given pier-cam's site is in the night
    And OmniSim's camera is not connected
    And OmniSim's output "Power1" is off
    And pier-cam is started with its power on the output "Power1"
    And pier-cam's state becomes "recording"
    When pier-cam stops
    Then OmniSim's output "Power1" stays on for 3 seconds

  Scenario: An output the power box does not report is named in the log once, and a connected camera is recorded all the same
    Given pier-cam's site is in the night
    And OmniSim's camera is connected
    When pier-cam is started with its power on the output "Pier Camera"
    Then pier-cam's state becomes "recording"
    And pier-cam logs 1 WARN line naming "Pier Camera" in 5 seconds
