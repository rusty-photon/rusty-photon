@serial
Feature: The servo's watchdog
  The driver feeds the servo's watchdog as APCC does, with its action In
  Place, where all of these hold: watchdog.enabled is true, the firmware
  is P02-19 or later, the controller is initialized, the action is known
  to be In Place, the operator has not disarmed it, and the safety work
  runs. Armed, it is reset at the cold start and every
  watchdog.reset_every (10 s). Disarming is an operator's act, written to
  the state record, holding across reloads and restarts until re-armed.

  The watchdog's commands are not captured, so until they are,
  watchdog.enabled true fails the load, naming the reason. The scenarios
  that feed it wait on the capture.

  Scenario: watchdog.enabled true fails the load until the commands are captured
    Given the configuration sets "mount.watchdog.enabled" to "true"
    When the service starts and fails
    Then the start fails, naming "watchdog"

  Scenario: WatchdogState reports the feed not armed, and why
    Given a running ap-mount service
    And a client is connected
    When a client calls the Action "WatchdogState"
    Then the request succeeds
    And the answer holds:
      | key                  | value |
      | enabled              | false |
      | armed                | false |
      | disarmed_by_operator | false |

  Scenario: The operator's disarm is written to the state record
    Given a running ap-mount service
    And a client is connected
    When a client calls the Action "DisarmWatchdog"
    Then the request succeeds
    And the answer holds:
      | key                  | value |
      | disarmed_by_operator | true  |
    And the state record holds "watchdog_disarmed" as "true"

  @wip
  Scenario: The operator's disarm survives a reload
    Given a running ap-mount service
    And a client is connected
    And a client calls the Action "DisarmWatchdog"
    When a setup-page save reloads the service
    Then the state record holds "watchdog_disarmed" as "true"

  Scenario: A disarm voids the park record
    Given the configuration sets "mount.park.resume_after_power_cut" to "true"
    And the state record holds:
      """
      {"verdict": "initialized", "park_record": {"state": "holds", "pose": "park_3"}}
      """
    And the controller is "parked"
    And a running ap-mount service
    And a client is connected
    When a client calls the Action "DisarmWatchdog"
    Then the state record holds "park_record.state" as "void"

  Scenario: ArmWatchdog clears the operator's disarm
    Given the state record holds:
      """
      {"verdict": "initialized", "watchdog_disarmed": true}
      """
    And a running ap-mount service
    And a client is connected
    When a client calls the Action "ArmWatchdog" with parameters:
      """
      {"action_in_place": true}
      """
    Then the request succeeds
    And the answer holds:
      | key                  | value |
      | disarmed_by_operator | false |
