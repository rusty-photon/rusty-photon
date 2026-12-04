@serial
Feature: Pulses
  PulseGuide up to 999 ms is one timed command (:Mn, :Ms, :Me or :Mw with
  three digits), sent after a fresh parked gate. Longer is a chain of
  ceil(duration / 999) segments of equal length, each sent once the
  previous one's time has passed, while the chain's claim holds and the
  latest status shows the mount unparked, tracking and not slewing. A
  duration of 0 is a success with nothing sent: the driver never sends a
  zero duration, which [CMD] reads as continuous motion. IsPulseGuiding
  is true from the call until the last segment's time has passed; Slewing
  never reads true for a pulse. AbortSlew, a park, a slew or sync, the
  guard's stop, a status showing parked, slewing or not tracking, an
  uninitialized verdict, the link dropping and a reload end a chain: no
  further segment is sent, and the segment in flight runs out.

  The single-command scenarios pulse for 900 ms and read IsPulseGuiding
  first, one Alpaca request after the pulse's own: a window of 900 ms
  for a round trip of milliseconds.

  Background:
    Given the controller is seeded with:
      | field               | value    |
      | connections_answer  | long     |
      | mount               | tracking |
      | hour_angle_hours    | -2.0     |
      | declination_degrees | 20.0     |
    And a running ap-mount service
    And a client is connected
    And the command log is noted

  Scenario Outline: A pulse <direction> of 900 ms is one command
    When a client pulses <direction> for 900 ms
    Then IsPulseGuiding reads "true"
    And the request succeeds
    And Slewing reads "false"
    And the controller received "<frame>" since the note

    Examples:
      | direction | frame    |
      | north     | :Mn900#  |
      | south     | :Ms900#  |
      | east      | :Me900#  |
      | west      | :Mw900#  |

  Scenario: A 2000 ms pulse is a chain of three equal segments summing to it
    When a client pulses north for 2000 ms
    And 3 seconds pass
    Then the pulses since the note are:
      | frame   |
      | :Mn667# |
      | :Mn667# |
      | :Mn666# |
    And IsPulseGuiding reads "false"

  Scenario: A zero duration succeeds with nothing sent
    When a client pulses north for 0 ms
    Then the request succeeds
    And the controller received nothing but reads since the note

  Scenario: A zero duration on a parked mount is refused while parked, nothing sent
    Given the controller changes to "parked"
    And the poll has read the controller twice
    And the command log is noted
    When a client pulses north for 0 ms
    Then the request fails with INVALID_WHILE_PARKED
    And the controller received nothing but reads since the note

  Scenario: Once IsPulseGuiding reads false the declination reads where the pulse left the mount
    When a client pulses north for 900 ms
    And a client waits until IsPulseGuiding reads false
    Then Declination reads the controller's declination

  Scenario: A pulse while one runs on the same axis is refused
    Given a client pulses north for 900 ms
    When a client pulses south for 500 ms
    Then the request fails with INVALID_OPERATION

  Scenario: Pulses on both axes at once are accepted
    Given a client pulses north for 900 ms
    When a client pulses east for 500 ms
    Then the request succeeds

  Scenario: A pulse on a parked mount is refused while parked
    Given the controller changes to "parked"
    And 2 polling intervals pass
    And the command log is noted
    When a client pulses north for 500 ms
    Then the request fails with INVALID_WHILE_PARKED
    And the controller received nothing but reads since the note

  Scenario: A pulse with tracking off is refused
    Given a client sets Tracking to "false"
    When a client pulses north for 500 ms
    Then the request fails with INVALID_OPERATION

  Scenario: AbortSlew ends a chain, the segment in flight running out
    Given a client pulses north for 3000 ms
    When a client calls AbortSlew
    And 4 seconds pass
    Then the pulses since the note are:
      | frame    |
      | :Mn750#  |
    And IsPulseGuiding reads "false"
