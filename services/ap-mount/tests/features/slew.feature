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

  Scenario: Slewing stays true across a status that lags the acceptance, and through the settle
    Given the configuration sets "mount.settle_after_slew" to "3s"
    And a setup-page save reloads the service
    And a client is connected
    When a client slews to right ascension 5.0 h and declination 20.0 degrees
    And the slew's goto ends on the controller
    Then Slewing reads "true"
    When 4 seconds pass
    Then Slewing reads "false"

  # Stage A8: a target judged against the horizon profile at its azimuth.

  @wip
  Scenario: A target below the horizon profile at its azimuth is refused, naming both
    Given the configuration sets "mount.guard.horizon" to:
      """
      [
        { "azimuth_degrees": 0.0, "altitude_degrees": 0.0 },
        { "azimuth_degrees": 90.0, "altitude_degrees": 40.0 },
        { "azimuth_degrees": 180.0, "altitude_degrees": 0.0 }
      ]
      """
    And a setup-page save reloads the service
    And a client is connected
    And the command log is noted
    When a client slews to a target at azimuth 90.0 degrees and altitude 30.0 degrees
    Then the request fails with INVALID_VALUE
    And the error names "horizon"
    And the error names "40"
    And the controller received nothing but reads since the note

  @wip
  Scenario: A target above the horizon profile at its azimuth is slewed to
    Given the configuration sets "mount.guard.horizon" to:
      """
      [
        { "azimuth_degrees": 0.0, "altitude_degrees": 0.0 },
        { "azimuth_degrees": 90.0, "altitude_degrees": 40.0 },
        { "azimuth_degrees": 180.0, "altitude_degrees": 0.0 }
      ]
      """
    And a setup-page save reloads the service
    And a client is connected
    When a client slews to a target at azimuth 270.0 degrees and altitude 30.0 degrees
    Then the request succeeds

  # Stage A8, and A0's capture of the meridian delay's read: the driver
  # judges a slew under a meridian delay only once it can read one, so
  # these stay @wip until A0 records that read and the simulator and the driver speak it.

  @wip
  Scenario: Under a meridian delay, a target the controller would take past the east limit is refused
    Given the controller changes with:
      | field                | value |
      | meridian_delay_hours | -2.0  |
    And the command log is noted
    When a client slews to hour angle -1.0 h and declination 20.0 degrees
    Then the request fails with INVALID_OPERATION
    And the controller received nothing but reads since the note

  @wip
  Scenario: Under a meridian delay, a target within the east limit is slewed to
    Given the controller changes with:
      | field                | value |
      | meridian_delay_hours | -2.0  |
    When a client slews to hour angle -0.3 h and declination 20.0 degrees
    Then the request succeeds

  @wip
  Scenario: Under a meridian delay, a target that would land in the guard's zone where :pS# reads East is refused
    The target's east excursion of 1 h is within the row's E of 2 h, and
    the single value of 3 h, unused beside the table, would admit it; only
    the table's smallest W of 0.5 h, where :pS# reads East, refuses it.

    Given the configuration sets "mount.guard.west_limit_hours" to "3.0"
    And the configuration sets "mount.guard.meridian_limits" to:
      """
      [
        { "declination_degrees": 0.0, "west_hours": 0.5, "east_hours": 0.5 },
        { "declination_degrees": 40.0, "west_hours": 2.0, "east_hours": 2.0 }
      ]
      """
    And a setup-page save reloads the service
    And a client is connected
    And the controller changes with:
      | field                | value |
      | meridian_delay_hours | -2.0  |
    And the command log is noted
    When a client slews to hour angle -1.0 h and declination 40.0 degrees
    Then the request fails with INVALID_OPERATION
    And the controller received nothing but reads since the note
