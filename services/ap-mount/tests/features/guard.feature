@serial
Feature: The guard
  The guard holds two limits, each a single value or a table in its
  place: the counterweight-up excursion in the mechanical hour angle
  (mount.guard.west_limit_hours or mount.guard.meridian_limits; the zone
  is W to 12 - W), and the horizon (mount.guard.min_altitude_degrees or
  mount.guard.horizon), against :GA# at :GZ#. At every tick, client or none, on an initialized
  controller that is not parked, tracks and is not slewing, a reading in
  the zone or below the floor makes the guard take the motion lock, read
  again, end every pulse chain and send :RT9#; the next tick confirms
  it, and a stop not confirmed is sent again at each tick. In that read
  a pointing, altitude or azimuth reply that does not decode leaves the
  reading's last good value stored, and the guard stands in for it as
  below, so no stop waits on a reading it plays no part in; a status that
  does not decode, or a failure on the wire, ends the attempt until the
  next tick. It acts on no
  slew and no park and gates no sync. Tracking true past a limit opens a
  grace of mount.guard.tracking_grace (60 s) for the slew that follows.

  The hour angle takes a sidereal time kept from an earlier read advanced
  to the right ascension's read, so a :GS# that does not decode does not
  freeze it. An altitude, or under a horizon profile an azimuth, read
  before the position is derived from the position and the site's
  latitude, so a :GA# or :GZ# that does not decode does not freeze it
  either. With no reply that decodes for 5 minutes from :GS#, from :GA#,
  or from :GZ# under a profile, the guard stops tracking as it does past
  a limit.

  Tracking carries a mount past the meridian on the side it stands on, so
  a patch that moves a tracking mount's hour angle names the side too.

  Background:
    Given the controller is seeded with:
      | field              | value |
      | connections_answer | long  |
      | fixed_limit_hours  | 3.0   |
    And the configuration sets "mount.guard.west_limit_hours" to "0.5"

  Scenario: A tracking mount found past the west limit has its tracking stopped and confirmed
    Given the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | -1.0     |
      | declination_degrees | 20.0     |
      | pier_side           | west     |
    And a running ap-mount service
    And the command log is noted
    When the controller changes with:
      | field            | value |
      | hour_angle_hours | 0.6   |
      | pier_side        | west  |
    Then ":RT9#" reaches the controller after the note
    And the controller is now "unparked and still"
    And the service log holds a warn line naming "west_limit_hours"

  Scenario: A tracking mount below the altitude floor has its tracking stopped
    Given the configuration sets "mount.guard.min_altitude_degrees" to "10.0"
    And the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | -6.0     |
      | declination_degrees | 0.0      |
    And a running ap-mount service
    When 2 polling intervals pass
    Then the controller is now "unparked and still"

  Scenario: A tracking mount past the west limit is stopped while its altitude read does not decode
    Given the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | -1.0     |
      | declination_degrees | 20.0     |
      | pier_side           | west     |
    And a running ap-mount service
    And the controller changes with:
      | field         | value    |
      | garbled_reads | [":GA#"] |
    And the command log is noted
    When the controller changes with:
      | field            | value |
      | hour_angle_hours | 0.6   |
      | pier_side        | west  |
    Then ":RT9#" reaches the controller after the note
    And the service log holds a warn line naming "west_limit_hours"

  Scenario: A tracking mount below the altitude floor is stopped while its declination read does not decode
    Given the configuration sets "mount.guard.min_altitude_degrees" to "10.0"
    And the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | -1.0     |
      | declination_degrees | 20.0     |
      | pier_side           | west     |
    And a running ap-mount service
    And the controller changes with:
      | field         | value    |
      | garbled_reads | [":GD#"] |
    And the command log is noted
    When the controller changes with:
      | field               | value |
      | hour_angle_hours    | -6.0  |
      | declination_degrees | 0.0   |
      | pier_side           | west  |
    Then ":RT9#" reaches the controller after the note
    And the service log holds a warn line naming "min_altitude_degrees"

  Scenario: A tracking mount below the altitude floor is stopped while its altitude read does not decode
    Given the configuration sets "mount.guard.min_altitude_degrees" to "10.0"
    And the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | -1.0     |
      | declination_degrees | 20.0     |
      | pier_side           | west     |
    And a running ap-mount service
    And the controller changes with:
      | field         | value    |
      | garbled_reads | [":GA#"] |
    And the command log is noted
    When the controller changes with:
      | field               | value |
      | hour_angle_hours    | -6.0  |
      | declination_degrees | 0.0   |
      | pier_side           | west  |
    Then ":RT9#" reaches the controller after the note
    And the service log holds a warn line naming "min_altitude_degrees"

  Scenario: A mount tracked below the horizon profile is stopped while its azimuth read does not decode
    Given the configuration sets "mount.guard.horizon" to:
      """
      [
        { "azimuth_degrees": 0.0, "altitude_degrees": 10.0 },
        { "azimuth_degrees": 180.0, "altitude_degrees": 30.0 }
      ]
      """
    And a running ap-mount service
    When the controller changes to tracking at azimuth 10.0 degrees and altitude 25.0 degrees
    And the poll has read the controller twice
    And the controller changes with:
      | field         | value    |
      | garbled_reads | [":GZ#"] |
    And the command log is noted
    And the controller changes to tracking at azimuth 90.0 degrees and altitude 15.0 degrees
    Then ":RT9#" reaches the controller after the note
    And the service log holds a warn line naming "horizon"

  Scenario: A mount tracking into the west limit is stopped while its sidereal time read does not decode
    Given the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | -1.0     |
      | declination_degrees | 20.0     |
      | pier_side           | west     |
    And a running ap-mount service
    And the controller changes with:
      | field         | value    |
      | garbled_reads | [":GS#"] |
    And the command log is noted
    When the controller changes with:
      | field            | value  |
      | hour_angle_hours | 0.4975 |
      | pier_side        | west   |
    Then ":RT9#" reaches the controller after the note
    And the service log holds a warn line naming "west_limit_hours"

  Scenario: A mount past a limit at a start is stopped by the first tick
    Given the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | 1.0      |
      | declination_degrees | 20.0     |
      | pier_side           | west     |
    When the service starts
    Then ":RT9#" reaches the controller after the note

  Scenario: Tracking true past a limit opens a grace for the slew that follows
    Given the configuration sets "mount.guard.tracking_grace" to "5s"
    And the controller is seeded with:
      | field               | value |
      | mount               | still |
      | hour_angle_hours    | 1.0   |
      | declination_degrees | 20.0  |
      | pier_side           | west  |
    And a running ap-mount service
    And a client is connected
    And a client sets Tracking to "true"
    And the command log is noted
    When 2 seconds pass
    Then the controller did not receive ":RT9#" since the note
    When 6 seconds pass
    Then the controller received ":RT9#" since the note

  Scenario: A slew out of a limit is never blocked
    Given the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | 1.0      |
      | declination_degrees | 20.0     |
      | pier_side           | west     |
      | slew_degrees_per_second | 30.0 |
    And a running ap-mount service
    And a client is connected
    And a client sets Tracking to "true"
    When a client slews to a target 30 degrees above the horizon
    Then the request succeeds

  Scenario: The guard does not act during a slew
    Given the controller is seeded with:
      | field                   | value |
      | slew_degrees_per_second | 0.5   |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And a client slews to right ascension 5.0 h and declination 20.0 degrees
    And the command log is noted
    When 4 polling intervals pass
    Then the controller did not receive ":RT9#" since the note

  Scenario: A sync that puts the mount past a limit is not gated, and the next tick stops tracking
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    When a client syncs to hour angle 1.0 h and declination 20.0 degrees
    Then the request succeeds
    When 2 polling intervals pass
    Then the controller is now "unparked and still"

  # The meridian table and the horizon profile, each in its single
  # value's place. The rows hold where :pS# reads West; where it
  # reads East the guard's W is the smallest west_hours of any row.

  Scenario: The west limit at a declination between two rows is interpolated between them
    Given the configuration sets "mount.guard.meridian_limits" to:
      """
      [
        { "declination_degrees": 0.0, "west_hours": 0.5, "east_hours": 0.5 },
        { "declination_degrees": 40.0, "west_hours": 1.5, "east_hours": 0.5 }
      ]
      """
    And the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | 0.9      |
      | declination_degrees | 20.0     |
      | pier_side           | west     |
    When the service starts
    And the poll has read the controller twice
    Then the controller did not receive ":RT9#" since the note
    And the controller is now "unparked and tracking"
    Given the command log is noted
    When the controller changes with:
      | field            | value |
      | hour_angle_hours | 1.1   |
      | pier_side        | west  |
    Then ":RT9#" reaches the controller after the note
    And the service log holds a warn line naming "meridian_limits"

  Scenario: Beyond the last row the last row's west limit holds, not one extrapolated past it
    Given the configuration sets "mount.guard.west_limit_hours" to "3.0"
    And the configuration sets "mount.guard.meridian_limits" to:
      """
      [
        { "declination_degrees": 0.0, "west_hours": 0.5, "east_hours": 0.5 },
        { "declination_degrees": 40.0, "west_hours": 1.5, "east_hours": 0.5 }
      ]
      """
    And the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | 1.7      |
      | declination_degrees | 60.0     |
      | pier_side           | west     |
    When the service starts
    Then ":RT9#" reaches the controller after the note

  Scenario: A single value beside its table goes unused, and the start says so
    Given the configuration sets "mount.guard.meridian_limits" to:
      """
      [ { "declination_degrees": 0.0, "west_hours": 2.0, "east_hours": 0.5 } ]
      """
    And the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | 1.0      |
      | declination_degrees | 20.0     |
      | pier_side           | west     |
    When the service starts
    And the poll has read the controller twice
    Then the controller did not receive ":RT9#" since the note
    And the controller is now "unparked and tracking"
    And the service log holds an info line naming "west_limit_hours"

  Scenario: A row whose east limit exceeds the table's smallest west limit refuses the start, naming the row
    Given the configuration sets "mount.guard.meridian_limits" to:
      """
      [
        { "declination_degrees": 0.0, "west_hours": 0.5, "east_hours": 0.25 },
        { "declination_degrees": 30.0, "west_hours": 2.0, "east_hours": 1.0 }
      ]
      """
    When the service starts and fails
    Then the start fails, naming "meridian_limits"
    And the start fails, naming "declination 30"

  Scenario: A table out of declination order refuses the start
    Given the configuration sets "mount.guard.meridian_limits" to:
      """
      [
        { "declination_degrees": 40.0, "west_hours": 1.0, "east_hours": 0.5 },
        { "declination_degrees": 0.0, "west_hours": 1.0, "east_hours": 0.5 }
      ]
      """
    When the service starts and fails
    Then the start fails, naming "meridian_limits"

  Scenario: A mount tracked past straight up is still inside the zone
    Given the controller is seeded with:
      | field               | value    |
      | fixed_limit_hours   | 6.5      |
      | mount               | tracking |
      | hour_angle_hours    | 6.2      |
      | declination_degrees | 20.0     |
      | pier_side           | west     |
    When the service starts
    Then ":RT9#" reaches the controller after the note

  Scenario: An east excursion within the west limit is left tracking
    Given the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | -0.3     |
      | declination_degrees | 20.0     |
      | pier_side           | east     |
    When the service starts
    And the poll has read the controller twice
    Then the controller did not receive ":RT9#" since the note
    And the controller is now "unparked and tracking"

  Scenario: An east excursion deeper than the west limit has its tracking stopped
    Given the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | -1.0     |
      | declination_degrees | 20.0     |
      | pier_side           | east     |
    When the service starts
    Then ":RT9#" reaches the controller after the note

  Scenario Outline: Where :pS# reads East the smallest west limit of the table holds
    The smallest W, 0.75 h at dec 20, differs from the first row's, the
    row at the mount's declination and the single value, unused beside
    the table: only the smallest stops the East-side mount at 1.0 h. The
    East-side mount sits below the horizon, so the floor is lowered out
    of the way.

    Given the configuration sets "mount.guard.west_limit_hours" to "3.0"
    And the configuration sets "mount.guard.min_altitude_degrees" to "-90.0"
    And the configuration sets "mount.guard.meridian_limits" to:
      """
      [
        { "declination_degrees": 0.0, "west_hours": 1.5, "east_hours": 0.25 },
        { "declination_degrees": 20.0, "west_hours": 0.75, "east_hours": 0.25 },
        { "declination_degrees": 40.0, "west_hours": 2.0, "east_hours": 0.25 }
      ]
      """
    And the controller is seeded with:
      | field               | value        |
      | mount               | tracking     |
      | hour_angle_hours    | <hour_angle> |
      | declination_degrees | 40.0         |
      | pier_side           | <side>       |
    When the service starts
    And the poll has read the controller twice
    Then the controller <outcome> ":RT9#" since the note

    Examples:
      | side | hour_angle | outcome         |
      | west | 1.0        | did not receive |
      | east | -11.0      | received        |

  Scenario: An east excursion is judged against W, not E
    The excursion of 0.5 h is past the row's E of 0.25 h and within its
    W of 1.0 h: the guard leaves it tracking.

    Given the configuration sets "mount.guard.west_limit_hours" to "3.0"
    And the configuration sets "mount.guard.meridian_limits" to:
      """
      [ { "declination_degrees": 0.0, "west_hours": 1.0, "east_hours": 0.25 } ]
      """
    And the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | -0.5     |
      | declination_degrees | 20.0     |
      | pier_side           | east     |
    When the service starts
    And the poll has read the controller twice
    Then the controller did not receive ":RT9#" since the note
    And the controller is now "unparked and tracking"

  Scenario: Below the horizon profile between two points, tracking is stopped
    Given the configuration sets "mount.guard.horizon" to:
      """
      [
        { "azimuth_degrees": 0.0, "altitude_degrees": 10.0 },
        { "azimuth_degrees": 180.0, "altitude_degrees": 30.0 }
      ]
      """
    And a running ap-mount service
    And the command log is noted
    When the controller changes to tracking at azimuth 90.0 degrees and altitude 15.0 degrees
    Then ":RT9#" reaches the controller after the note
    And the service log holds a warn line naming "horizon"

  Scenario: Above the horizon profile between two points, tracking goes on
    Given the configuration sets "mount.guard.horizon" to:
      """
      [
        { "azimuth_degrees": 0.0, "altitude_degrees": 10.0 },
        { "azimuth_degrees": 180.0, "altitude_degrees": 30.0 }
      ]
      """
    And a running ap-mount service
    And the command log is noted
    When the controller changes to tracking at azimuth 90.0 degrees and altitude 25.0 degrees
    And the poll has read the controller twice
    Then the controller did not receive ":RT9#" since the note

  Scenario: The horizon profile is interpolated across north
    Given the configuration sets "mount.guard.horizon" to:
      """
      [
        { "azimuth_degrees": 90.0, "altitude_degrees": 5.0 },
        { "azimuth_degrees": 270.0, "altitude_degrees": 25.0 }
      ]
      """
    And a running ap-mount service
    And the command log is noted
    When the controller changes to tracking at azimuth 10.0 degrees and altitude 12.0 degrees
    Then ":RT9#" reaches the controller after the note

  Scenario: The altitude floor beside a profile goes unused
    Given the configuration sets "mount.guard.min_altitude_degrees" to "40.0"
    And the configuration sets "mount.guard.horizon" to:
      """
      [ { "azimuth_degrees": 0.0, "altitude_degrees": 0.0 } ]
      """
    And a running ap-mount service
    And the command log is noted
    When the controller changes to tracking at azimuth 90.0 degrees and altitude 20.0 degrees
    And the poll has read the controller twice
    Then the controller did not receive ":RT9#" since the note
    And the service log holds an info line naming "min_altitude_degrees"
