@serial
Feature: Park poses and Park
  The driver parks at one of Astro-Physics' Park 1 to 5, park.position
  (park_3 by default), mirrored in the southern hemisphere. Each pose is
  slewed to by hour angle and declination and then parked where it
  stands: under the motion lock a fresh status read, then :RT9#, :Sd, :Sh
  and :MS#; after the goto, a fresh reading at the pose, then :KA#. Park
  returns once the goto is accepted with Slewing true and AtPark false;
  AtPark reads false while the park is in flight whatever the status
  says, and turns true after the :KA# is confirmed, before Slewing turns
  false.

  The poses (northern hemisphere, latitude phi):
    park_1  hour angle +11:59:59.80, declination 90 - phi, east side reads East
    park_2  hour angle -06:00:00.00, declination 0, reads West
    park_3  hour angle -06:00:00.00, declination 90 less the pole margin, reads West
    park_4  hour angle +00:00:00.20, declination -(90 - phi), reads East
    park_5  hour angle -11:59:59.80, declination 90 - phi, reads West
  A mount is at a pose when its declination is within 0.25 degrees, its
  hour angle within 1 minute of time around the circle, and :pS# reads the
  pose's side. Park 1 and Park 5 are told apart by the side alone.

  Background:
    Given the controller is seeded with:
      | field                   | value |
      | connections_answer      | long  |
      | slew_degrees_per_second | 30.0  |
      | site_latitude_degrees   | 31.5  |

  Scenario Outline: A park to <pose> in the <hemisphere> sends :RT9#, the pose's target and a goto, then :KA# at the pose
    Given the configuration sets "mount.park.position" to "<pose>"
    And the configuration sets "mount.site.latitude_degrees" to "<latitude>"
    And the controller is seeded with:
      | field                 | value      |
      | site_latitude_degrees | <latitude> |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls Park
    Then the request succeeds
    And AtPark reads "false"
    And Slewing reads "true"
    And the controller received, in order, since the note:
      | frame              |
      | :RT9#              |
      | :Sd<declination>#  |
      | :Sh<hour_angle>#   |
      | :MS#               |
    When the park ends
    Then AtPark reads "true"
    And Slewing reads "false"
    And the controller received ":KA#" since the note
    And the controller is now "parked"

    Examples:
      | pose   | hemisphere | latitude | declination   | hour_angle   |
      | park_1 | north      | 31.5     | +58*30:00.0   | +11:59:59.80 |
      | park_2 | north      | 31.5     | +00*00:00.0   | -06:00:00.00 |
      | park_3 | north      | 31.5     | +89*59:00.0   | -06:00:00.00 |
      | park_4 | north      | 31.5     | -58*30:00.0   | +00:00:00.20 |
      | park_5 | north      | 31.5     | +58*30:00.0   | -11:59:59.80 |
      | park_1 | south      | -31.5    | -58*30:00.0   | +11:59:59.80 |
      | park_2 | south      | -31.5    | +00*00:00.0   | -06:00:00.00 |
      | park_3 | south      | -31.5    | -89*59:00.0   | -06:00:00.00 |
      | park_4 | south      | -31.5    | +58*30:00.0   | +00:00:00.20 |
      | park_5 | south      | -31.5    | -58*30:00.0   | -11:59:59.80 |

  Scenario: The pole margin sets Park 3's declination
    Given the configuration sets "mount.pole_margin_arcseconds" to "120.0"
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls Park
    Then the controller received ":Sd+89*58:00.0#" since the note

  Scenario: A mount already parked at the pose is a success with nothing sent
    Given the controller is "parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls Park
    Then the request succeeds
    And AtPark reads "true"
    And the controller received nothing but reads since the note

  Scenario: A mount parked away from the pose is re-parked, AtPark false while the status still shows the old park
    Given the controller is seeded with:
      | field               | value |
      | mount               | parked |
      | hour_angle_hours    | 2.0   |
      | declination_degrees | 30.0  |
    And the controller is seeded with:
      | field                   | value |
      | slew_degrees_per_second | 1.0   |
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls Park
    Then the request succeeds
    And AtPark reads "false"
    And the controller received, in order, since the note:
      | frame |
      | :Q#   |
      | :RT9# |
      | :Sd   |
      | :Sh   |
      | :MS#  |
    And the controller did not receive ":KA#" since the note

  Scenario: Park 1 is told from Park 5 by its side
    Given the configuration sets "mount.park.position" to "park_1"
    And the controller is seeded with:
      | field               | value  |
      | mount               | parked |
      | hour_angle_hours    | -11.99995 |
      | declination_degrees | 58.5   |
      | pier_side           | west   |
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls Park
    Then the controller received ":Q#" since the note

  Scenario: A park refused below the horizon fails with the controller's reason and leaves the mount still
    Given the configuration sets "mount.park.position" to "park_2"
    And the controller is seeded with:
      | field         | value |
      | horizon_check | true  |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    When a client calls Park
    Then the request fails with INVALID_OPERATION
    And the error names "below horizon"
    And the controller is now "unparked and still"
    And the service log holds a warn line naming "park"

  Scenario: A park whose goto is refused in silence fails once the silence is confirmed
    Given the controller is seeded with:
      | field       | value           |
      | goto_answer | refuse_silently |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    When a client calls Park
    Then the request fails with INVALID_OPERATION
    And the error names "without a reason"
    And the controller is now "unparked and still"

  Scenario: A park whose goto ends away from its pose fails and is left still and not parked
    A meridian delay of +1 h moves the meridian west of Park 4's hour angle,
    +00:00:00.20, so the controller takes its goto on the West side, where
    the pose reads East.
    Given the configuration sets "mount.park.position" to "park_4"
    And the controller is seeded with:
      | field                | value |
      | meridian_delay_hours | 1.0   |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    When a client calls Park
    And the park ends
    Then AtPark reads "false"
    And the controller did not receive ":KA#" since the note
    And the controller is now "unparked and still"
    And the service log holds a warn line naming "away from"

  Scenario: An aborted park leaves the mount still and not parked
    Given the controller is seeded with:
      | field                   | value |
      | slew_degrees_per_second | 1.0   |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And a client calls Park
    When a client calls AbortSlew
    And 2 polling intervals pass
    Then the controller is now "unparked and still"
    And AtPark reads "false"
    And Slewing reads "false"

  Scenario: A park is served while the safety work has stopped
    Given the controller is seeded with:
      | field                   | value    |
      | mount                   | tracking |
      | hour_angle_hours        | -2.0     |
      | declination_degrees     | 20.0     |
      | slew_degrees_per_second | 1.0      |
    And a running ap-mount service
    And a client is connected
    When the controller changes with:
      | field          | value |
      | reply_delay_ms | 1500  |
    And 8 polling intervals pass
    And a client calls Park
    Then the request succeeds

  Scenario: A link dropped mid-park finishes with :KA# after the reconnect
    Given the controller is seeded with:
      | field                   | value |
      | slew_degrees_per_second | 2.0   |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And a client calls Park
    When the link drops
    And 10 seconds pass
    And the link comes back
    And the park ends
    Then AtPark reads "true"
    And the controller received ":KA#" since the note

  # The servo's Auto-Park, on as on rig2, parks the mount where the cut
  # stops it, so AtPark follows that status while the park itself fails.
  Scenario: A link dropped mid-park after a power cut fails the park, nothing sent
    Given the controller is seeded with:
      | field                   | value |
      | slew_degrees_per_second | 1.0   |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And a client calls Park
    When the controller's power is cut
    And the controller's power comes back
    And 4 polling intervals pass
    Then AtPark reads "true"
    And Slewing reads "false"
    And the controller did not receive ":KA#" since the note
