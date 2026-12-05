@serial
Feature: Blocking slews
  SlewToCoordinates and SlewToTarget run the asynchronous slew, its gates
  and refusals in their order up to the goto's acceptance, and then wait,
  holding no lock, until the goto has ended, the settle has passed and
  Slewing reads false. The deadline is a full traverse at the status's
  slew rate plus the settle, times mount.slew.blocking_deadline_factor
  (2), never less than mount.slew.blocking_deadline_floor (60 s). A
  deadline that passes is the call's, not the goto's: the goto goes on.

  Background:
    Given the controller is seeded with:
      | field                   | value |
      | connections_answer      | long  |
      | slew_degrees_per_second | 10.0  |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected

  Scenario: A blocking slew returns once the goto has ended and Slewing reads false
    When a client slews and waits to right ascension 5.0 h and declination 20.0 degrees
    Then the request succeeds
    And Slewing reads "false"
    And the controller is now "unparked and tracking"

  Scenario: Once a blocking slew returns the pointing reads where the goto left the mount
    When a client slews and waits to right ascension 5.0 h and declination 20.0 degrees
    Then the request succeeds
    And RightAscension reads the controller's right ascension
    And Declination reads the controller's declination

  Scenario: A blocking slew is refused as the asynchronous slew is
    Given a client sets Tracking to "false"
    When a client slews and waits to right ascension 5.0 h and declination 20.0 degrees
    Then the request fails with INVALID_OPERATION

  Scenario: The deadline's error leaves the goto going on
    Given the configuration sets "mount.slew.blocking_deadline_floor" to "10s"
    And the configuration sets "mount.slew.blocking_deadline_factor" to "1.0"
    And the controller changes with:
      | field                   | value |
      | slew_degrees_per_second | 0.5   |
    And a setup-page save reloads the service
    And a client is connected
    When a client slews and waits to right ascension 5.0 h and declination 20.0 degrees
    Then the request fails with INVALID_OPERATION
    And the error names "did not end within"
    And Slewing reads "true"

  Scenario: An AbortSlew taken while the call waits ends it with the slew aborted
    Given the controller changes with:
      | field                   | value |
      | slew_degrees_per_second | 0.5   |
    When a client slews and waits, and another client calls AbortSlew after 2 seconds
    Then the waiting request fails with INVALID_OPERATION
    And the error names "the slew was aborted"
    And the controller received ":Q#" since the note

  Scenario: A Park during the wait supersedes the slew and ends the wait
    Given the controller changes with:
      | field                   | value |
      | slew_degrees_per_second | 0.5   |
    When a client slews and waits, and another client calls Park after 2 seconds
    Then the waiting request fails with INVALID_OPERATION
    And the error names "a park superseded the slew"

  Scenario: A client that hangs up leaves the slew running
    Given the controller changes with:
      | field                   | value |
      | slew_degrees_per_second | 1.0   |
    When a client slews and waits, and hangs up after 2 seconds
    Then Slewing reads "true"
    And the controller did not receive ":Q#" since the note

  Scenario: A reload ends the wait at once, the goto going on on the controller
    Given the controller changes with:
      | field                   | value |
      | slew_degrees_per_second | 0.5   |
    When a client slews and waits, and a setup-page save reloads the service after 2 seconds
    Then the waiting request fails with INVALID_OPERATION
    And the controller is now "slewing"
