@wip @serial
Feature: Custom Actions
  SupportedActions lists six names, matched without regard to case:
  ParkMatchesPowerUpPose, PemState, InitializeController, WatchdogState,
  DisarmWatchdog and ArmWatchdog. Each answers NOT_CONNECTED while the
  device is not connected and takes its parameters, where it has any, as
  a JSON object. None moves the mount but the initialization, an
  operator's act whose assertions are its input, and none carries
  configuration. Any other name answers ACTION_NOT_IMPLEMENTED.

  Scenario: SupportedActions lists the six Actions
    Given a running ap-mount service
    And a client is connected
    When a client reads SupportedActions
    Then the answer lists:
      | action                 |
      | ParkMatchesPowerUpPose |
      | PemState               |
      | InitializeController   |
      | WatchdogState          |
      | DisarmWatchdog         |
      | ArmWatchdog            |

  Scenario: An Action's name is matched without regard to case
    Given a running ap-mount service
    And a client is connected
    When a client calls the Action "pemstate"
    Then the request succeeds

  Scenario: An Action answers NOT_CONNECTED while the device is not connected
    Given a running ap-mount service
    When a client calls the Action "PemState"
    Then the request fails with NOT_CONNECTED

  Scenario: An unknown name answers ACTION_NOT_IMPLEMENTED
    Given a running ap-mount service
    And a client is connected
    When a client calls the Action "SetSite"
    Then the request fails with ACTION_NOT_IMPLEMENTED

  Scenario: ParkMatchesPowerUpPose moves nothing and ignores its parameters
    Given the controller is "parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls the Action "ParkMatchesPowerUpPose" with parameters:
      """
      {"anything": 1}
      """
    Then the request succeeds
    And the answer holds:
      | key    | value |
      | record | none  |
    And the controller received nothing but reads since the note
