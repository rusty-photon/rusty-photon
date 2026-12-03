@serial
Feature: Slews and a goto's reply
  SlewToCoordinatesAsync and SlewToTargetAsync send :Sr, :Sd (each
  answering 1) and :MS# under the motion lock, after a fresh status read.
  :MS# answers 0 when it accepts, 1 and a reason padded to 32 characters
  when the horizon check refuses, and nothing at all when it refuses for
  any other reason ([CMD]). The transport waits transport.goto_silence
  (1 s) for its first byte and then transport.goto_settle (250 ms) of
  quiet. A late 0 within the settle is an accepted goto. A silence is
  confirmed before it is a refusal: two status and position reads
  goto_silence apart, either showing a slew or motion, or the position
  having moved more than tracking moves it, make the goto accepted.

  Slewing reads true from acceptance until the goto has ended and the
  settle has passed; a status that shows no slew within
  mount.slew.status_lag (2 s) of acceptance does not end it. Tracking
  must be on. A target inside the pole margin, or below the guard's
  altitude floor, is refused.

  Background:
    Given the controller is seeded with:
      | field                   | value |
      | connections_answer      | long  |
      | slew_degrees_per_second | 10.0  |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted

  Scenario: An accepted goto sends :Sr, :Sd and :MS# and reads Slewing true
    When a client slews to right ascension 5.0 h and declination 20.0 degrees
    Then the request succeeds
    And Slewing reads "true"
    And the controller received, in order, since the note:
      | frame             |
      | :Sr05:00:00.00#   |
      | :Sd+20*00:00.0#   |
      | :MS#              |
    And TargetRightAscension reads "5"
    And TargetDeclination reads "20"

  @wip
  Scenario: A goto refused below the horizon answers INVALID_OPERATION naming the reason
    Given the controller changes with:
      | field         | value |
      | horizon_check | true  |
    And the configuration sets "mount.guard.min_altitude_degrees" to "-90.0"
    And a setup-page save reloads the service
    And a client is connected
    When a client slews to a target 10 degrees below the horizon
    Then the request fails with INVALID_OPERATION
    And the error names "Object is below horizon"

  Scenario: A goto refused in silence is confirmed and answers without a reason
    Given the controller changes with:
      | field       | value           |
      | goto_answer | refuse_silently |
    When a client slews to right ascension 5.0 h and declination 20.0 degrees
    Then the request fails with INVALID_OPERATION
    And the error names "the controller refused the goto without a reason"
    And Slewing reads "false"

  Scenario: A late 0 after the silence bound and within the settle is an accepted goto
    Given the controller changes with:
      | field               | value |
      | goto_reply_delay_ms | 1100  |
    When a client slews to right ascension 5.0 h and declination 20.0 degrees
    Then the request succeeds
    And Slewing reads "true"

  Scenario: A silence followed by a status showing the slew is an accepted goto
    Given the controller changes with:
      | field               | value |
      | goto_reply_delay_ms | 3000  |
    When a client slews to right ascension 5.0 h and declination 20.0 degrees
    Then the request succeeds
    And Slewing reads "true"

  Scenario: A slew with tracking off is refused
    Given a client sets Tracking to "false"
    And the command log is noted
    When a client slews to right ascension 5.0 h and declination 20.0 degrees
    Then the request fails with INVALID_OPERATION
    And the controller received nothing but reads since the note

  Scenario: A slew on a parked mount is refused while parked
    Given the controller changes to "parked"
    And 2 polling intervals pass
    And the command log is noted
    When a client slews to right ascension 5.0 h and declination 20.0 degrees
    Then the request fails with INVALID_WHILE_PARKED
    And the controller received nothing but reads since the note

  Scenario: A target inside the pole margin is refused, naming the margin
    When a client slews to right ascension 5.0 h and declination 89.99 degrees
    Then the request fails with INVALID_VALUE
    And the error names "60"
    And the controller received nothing but reads since the note

  @wip
  Scenario: A target below the altitude floor is refused, naming both
    Given the configuration sets "mount.guard.min_altitude_degrees" to "20.0"
    And a setup-page save reloads the service
    And a client is connected
    And the command log is noted
    When a client slews to a target 10 degrees above the horizon
    Then the request fails with INVALID_VALUE
    And the controller received nothing but reads since the note

  Scenario Outline: Coordinates out of range are refused as invalid values
    When a client slews to right ascension <ra> h and declination <dec> degrees
    Then the request fails with INVALID_VALUE

    Examples:
      | ra   | dec   |
      | 24.0 | 20.0  |
      | -1.0 | 20.0  |
      | 5.0  | 90.5  |
      | 5.0  | -91.0 |

  @wip
  Scenario: Slewing stays true across a status that lags the acceptance, and through the settle
    Given the configuration sets "mount.settle_after_slew" to "3s"
    And a setup-page save reloads the service
    And a client is connected
    When a client slews to right ascension 5.0 h and declination 20.0 degrees
    And the slew's goto ends on the controller
    Then Slewing reads "true"
    When 4 seconds pass
    Then Slewing reads "false"
