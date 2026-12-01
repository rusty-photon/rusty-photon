@wip @serial
Feature: The controller page
  The mount's setup page has a controller view at
  /setup/v1/telescope/0/setup?controller. Its GET shows the link, the
  verdict, the mount, the site and the clock beside the configured site
  and the host's clock, PEM, the guide rate, the custom rates, the park
  record, the watchdog and the last initialization's outcome, and changes
  nothing. Its POST runs the command its hidden command field names (stop,
  initialize, declare_initialized, disarm_watchdog, arm_watchdog) and
  answers 303 to the page, which shows the outcome once. A POST from
  another site is 403, an unknown command 400, a box not ticked 422, a
  precondition not met 409, each with nothing run.

  Background:
    Given a running ap-mount service

  Scenario: The page's GET shows the controller and changes nothing
    Given the command log is noted
    When the operator opens the controller page
    Then the controller page answers 200
    And the controller page shows "VCP4-P02-22"
    And the controller page shows "initialized"
    And the controller received nothing but reads since the note

  Scenario: The stop halts a slewing mount and stops its tracking, each confirmed
    Given the controller changes to "slewing"
    And the command log is noted
    When the operator runs "stop" on the controller page
    Then the controller page answers 303
    And the controller received ":Q#" since the note
    And the controller received ":RT9#" since the note

  Scenario: The stop sends a parked mount nothing
    Given the controller changes to "parked"
    And the command log is noted
    When the operator runs "stop" on the controller page
    Then the controller page answers 303
    And the controller received nothing but reads since the note

  Scenario: A command the page does not know is 400, nothing run
    Given the command log is noted
    When the operator runs "slew" on the controller page
    Then the controller page answers 400
    And the controller received nothing but reads since the note

  Scenario: A POST from another site is 403, nothing run
    Given the command log is noted
    When the operator runs "stop" on the controller page from the origin "http://elsewhere.invalid"
    Then the controller page answers 403
    And the controller received nothing but reads since the note
