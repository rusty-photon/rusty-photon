@serial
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

  Scenario: The page shows a command's outcome once, and a refresh shows none
    When the operator runs "stop" on the controller page
    And the operator opens the page the redirect names
    Then the controller page shows "Stopped"
    When the operator opens the page the redirect names
    Then the controller page does not show "Stopped"

  Scenario: Initializing an initialized controller is 409, nothing sent
    Given the command log is noted
    When the operator runs "initialize" on the controller page with:
      | field        | value  |
      | source       | park_3 |
      | power_cycled | on     |
      | at_pose      | on     |
    Then the controller page answers 409
    And the controller page shows "the controller is initialized"
    And the controller received nothing but reads since the note

  Scenario: Declaring an initialized controller is 409, nothing sent
    Given the command log is noted
    When the operator runs "declare_initialized" on the controller page with:
      | field     | value |
      | confirmed | on    |
    Then the controller page answers 409
    And the controller page shows "there is no verdict to clear"
    And the controller received nothing but reads since the note

  Scenario: A declaration without its box ticked is 422, nothing sent
    Given the command log is noted
    When the operator runs "declare_initialized" on the controller page
    Then the controller page answers 422
    And the controller received nothing but reads since the note

  Scenario: The initialization form preselects no source
    When the operator opens the controller page
    Then the controller page answers 200
    And the controller page selects no source

  Scenario: An initialization with no source chosen is 422, nothing sent
    Given the command log is noted
    When the operator runs "initialize" on the controller page with:
      | field        | value |
      | power_cycled | on    |
      | at_pose      | on    |
    Then the controller page answers 422
    And the controller received nothing but reads since the note

  Scenario: A source the page does not offer is 422, nothing sent
    Given the command log is noted
    When the operator runs "initialize" on the controller page with:
      | field        | value  |
      | source       | park_9 |
      | power_cycled | on     |
      | at_pose      | on     |
    Then the controller page answers 422
    And the controller received nothing but reads since the note

  Scenario: The page's disarm and arm are written to the state record, nothing sent
    Given the command log is noted
    When the operator runs "disarm_watchdog" on the controller page
    Then the controller page answers 303
    And the state record holds "watchdog_disarmed" as "true"
    When the operator runs "arm_watchdog" on the controller page with:
      | field           | value |
      | action_in_place | on    |
    Then the controller page answers 303
    And the state record holds "watchdog_disarmed" as "false"
    And the controller received nothing but reads since the note

  Scenario: The arm without its box ticked is 422, the disarm kept
    When the operator runs "disarm_watchdog" on the controller page
    And the operator runs "arm_watchdog" on the controller page
    Then the controller page answers 422
    And the state record holds "watchdog_disarmed" as "true"
