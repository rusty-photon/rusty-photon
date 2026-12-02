@wip @serial
Feature: Sync
  A sync is a recalibration: :Sr, :Sd, then :CMR#, which keeps the pier
  side. The controller's Coordinates     matched.        # is a success,
  the pointing reads refreshed at once; any other reply is
  INVALID_OPERATION naming it. A sync is refused on a parked mount, while
  slewing, on an uninitialized controller, and inside the pole margin. A
  sync with tracking off is accepted. :CM# serves only the initialization
  at a named pose.

  Background:
    Given the controller is seeded with:
      | field              | value |
      | connections_answer | long  |

  Scenario: A sync recalibrates with :CMR# and refreshes the pointing
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client syncs to right ascension 5.0 h and declination 20.0 degrees
    Then the request succeeds
    And the controller received, in order, since the note:
      | frame           |
      | :Sr05:00:00.00# |
      | :Sd+20*00:00.0# |
      | :CMR#           |
    And the controller did not receive ":CM#" since the note
    And Declination reads "20"

  Scenario: A sync with tracking off is accepted
    Given the controller is "unparked and still"
    And a running ap-mount service
    And a client is connected
    When a client syncs to right ascension 5.0 h and declination 20.0 degrees
    Then the request succeeds

  Scenario: A sync on a parked mount is refused while parked
    Given the controller is "parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client syncs to right ascension 5.0 h and declination 20.0 degrees
    Then the request fails with INVALID_WHILE_PARKED
    And the controller received nothing but reads since the note

  Scenario: A sync while slewing is refused
    Given the controller is "slewing"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client syncs to right ascension 5.0 h and declination 20.0 degrees
    Then the request fails with INVALID_OPERATION
    And the controller received nothing but reads since the note

  Scenario: A sync inside the pole margin is refused
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    When a client syncs to right ascension 5.0 h and declination -89.99 degrees
    Then the request fails with INVALID_VALUE
