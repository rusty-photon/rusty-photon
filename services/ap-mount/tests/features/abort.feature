@serial
Feature: Abort
  AbortSlew on a parked mount answers INVALID_WHILE_PARKED with nothing
  sent, since a quit would end the park. With a slew, a park, a goto or a
  move in flight it sends :Q#, voids the claim and ends every pulse
  chain; with nothing moving it succeeds with nothing sent. It returns
  once the quit is written, with Slewing true until a status read shows
  the axes still.

  Background:
    Given the controller is seeded with:
      | field                   | value |
      | connections_answer      | long  |
      | slew_degrees_per_second | 1.0   |

  Scenario: A parked mount refuses AbortSlew with nothing sent
    Given the controller is "parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls AbortSlew
    Then the request fails with INVALID_WHILE_PARKED
    And the controller received nothing but reads since the note

  Scenario: An idle mount accepts AbortSlew with nothing sent
    Given the controller is "unparked and still"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls AbortSlew
    Then the request succeeds
    And the controller received nothing but reads since the note

  Scenario: A slew in flight is stopped with :Q#
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And a client slews to right ascension 5.0 h and declination 20.0 degrees
    And the command log is noted
    When a client calls AbortSlew
    Then the request succeeds
    And the controller received ":Q#" since the note
    When 2 polling intervals pass
    Then Slewing reads "false"

  Scenario: A move with no end of its own is stopped with :Q#
    The start stops a move it finds, so the move begins once the service
    runs: a keypad button held.
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the controller changes to "moving"
    And 2 polling intervals pass
    And the command log is noted
    When a client calls AbortSlew
    Then the request succeeds
    And the controller received ":Q#" since the note
    And the controller is now "unparked and tracking"

  Scenario: A goto another commander started is stopped with :Q#
    Given the controller is "slewing"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls AbortSlew
    Then the controller received ":Q#" since the note
