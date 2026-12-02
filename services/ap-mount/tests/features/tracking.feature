@serial
Feature: Tracking
  Tracking reads the status: tracking unless the second character is 9.
  Tracking true sends the selected rate's command (:RT2# sidereal, :RT0#
  lunar, :RT1# solar, :RT8# King) and confirms it; Tracking false sends
  :RT9# and confirms it, and on a parked mount sends nothing. Tracking true
  is refused on a parked mount (INVALID_WHILE_PARKED) and while a park is
  in flight. TrackingRate written while the mount tracks is sent at once;
  written while it does not, it is kept and sent at the next Tracking
  true, since every rate command but :RT9# starts tracking. A custom rate
  left in the servo reads as sidereal; RightAscensionRate and
  DeclinationRate read 0 with none set, and their writes answer
  NOT_IMPLEMENTED.

  Background:
    Given the controller is seeded with:
      | field              | value |
      | connections_answer | long  |

  @wip
  Scenario Outline: Tracking true at <rate> sends <command>
    Given the controller is "unparked and still"
    And a running ap-mount service
    And a client is connected
    And a client sets TrackingRate to "<rate>"
    And the command log is noted
    When a client sets Tracking to "true"
    Then the request succeeds
    And the controller received "<command>" since the note
    And Tracking reads "true"

    Examples:
      | rate     | command |
      | sidereal | :RT2#   |
      | lunar    | :RT0#   |
      | solar    | :RT1#   |
      | king     | :RT8#   |

  @wip
  Scenario: A rate written while tracking is off is kept, nothing sent until tracking starts
    Given the controller is "unparked and still"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client sets TrackingRate to "lunar"
    Then the controller received nothing but reads since the note
    And TrackingRate reads "Lunar"
    And Tracking reads "false"

  @wip
  Scenario: A rate written while tracking is sent at once
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client sets TrackingRate to "solar"
    Then the controller received ":RT1#" since the note

  @wip
  Scenario: Tracking false sends :RT9#
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client sets Tracking to "false"
    Then the request succeeds
    And the controller received ":RT9#" since the note
    And Tracking reads "false"

  @wip
  Scenario: Tracking false on a parked mount sends nothing
    Given the controller is "parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client sets Tracking to "false"
    Then the request succeeds
    And the controller received nothing but reads since the note

  @wip
  Scenario: Tracking true on a parked mount is refused while parked
    Given the controller is "parked"
    And a running ap-mount service
    And a client is connected
    When a client sets Tracking to "true"
    Then the request fails with INVALID_WHILE_PARKED

  Scenario: A custom rate left in the servo reads as sidereal
    Given the controller is seeded with:
      | field           | value |
      | custom_rate_set | true  |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    Then TrackingRate reads "Sidereal"

  Scenario: The rate properties read 0 with no custom rate, and refuse writes
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    Then RightAscensionRate reads "0"
    And DeclinationRate reads "0"
    When a client sets RightAscensionRate to "0.1"
    Then the request fails with NOT_IMPLEMENTED

  Scenario: TrackingRates lists King only on firmware that has it
    Given a running ap-mount service
    And a client is connected
    Then TrackingRates reads "[Sidereal, Lunar, Solar, King]"
