@serial
Feature: The guard
  The guard holds two limits: mount.guard.west_limit_hours, the
  counterweight-up excursion in the mechanical hour angle (the zone is
  west_limit to 12 - west_limit), and mount.guard.min_altitude_degrees,
  against :GA#. At every tick, client or none, on an initialized
  controller that is not parked, tracks and is not slewing, a reading in
  the zone or below the floor makes the guard take the motion lock, read
  again, end every pulse chain and send :RT9#; the next tick confirms
  it, and a stop not confirmed is sent again at each tick. It acts on no
  slew and no park and gates no sync. Tracking true past a limit opens a
  grace of mount.guard.tracking_grace (60 s) for the slew that follows.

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

  Scenario: A mount past a limit at a start is stopped by the first tick
    Given the controller is seeded with:
      | field               | value    |
      | mount               | tracking |
      | hour_angle_hours    | 1.0      |
      | declination_degrees | 20.0     |
      | pier_side           | west     |
    When the service starts
    And 2 polling intervals pass
    Then the controller received ":RT9#" since the note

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
