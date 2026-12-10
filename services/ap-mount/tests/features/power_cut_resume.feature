@serial
Feature: The resume after a power cut
  Where mount.park.resume_after_power_cut is true, a mount parked by the
  driver at the configured pose and then cut off resumes at the first
  Unpark after the power returns: the record voided first, the clock and
  the site written and read back, :PO# (which restores the calibration
  the driver's :KA# stored) and :RT9#, :pP# unless configured off, then a
  status read showing not parked, tracking stopped and PEM as set, :GD# no
  longer the signature, and the reading within the tolerance of the
  recorded pose. It leaves the mount unparked and not tracking. A connect
  and a start never resume.

  The park record holds when a park of the driver's ended at the
  configured pose. It is voided before anything that ends a park, by any
  motion a tick shows, by a reading of an initialized controller away
  from the recorded pose, and by the operator's disarm of the watchdog.
  A void for motion, which the status alone decides, does not wait on a
  position read that does not decode, and a parked mount's position is
  judged only on a reading taken whole and afresh. It does not hold when the
  configured pose, site or endpoint differs from the record's.
  ParkMatchesPowerUpPose reads it.

  The power-up replies are rig2's captured VCP4-P02-22 power-up, and
  the replies after :PO# its capture after APCC's park-off. How a
  controller parked with :KA# reports a power-up with Auto-Park off rests
  on [CMD]'s text until it is captured.

  Background:
    Given the configuration sets "mount.park.resume_after_power_cut" to "true"
    And the controller is seeded with:
      | field                   | value |
      | connections_answer      | long  |
      | slew_degrees_per_second | 30.0  |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected

  Scenario: The dawn park writes a holding record and ParkMatchesPowerUpPose reads true
    When a client calls Park
    And the park ends
    And a client calls the Action "ParkMatchesPowerUpPose"
    Then the answer holds:
      | key                    | value  |
      | matches                | true   |
      | resume_after_power_cut | true   |
      | park_pose              | park_3 |
      | record                 | holds  |
      | recorded_pose          | park_3 |

  Scenario: The first Unpark after a cut resumes from the stored park
    Given a client calls Park
    And the park ends
    And the controller's power is cut
    And the controller's power comes back
    And the command log is noted
    When a client calls Unpark
    Then the request succeeds
    And the controller received, in order, since the note:
      | frame |
      | :SG   |
      | :SC   |
      | :SL   |
      | :St   |
      | :Sg   |
      | :PO#  |
      | :RT9# |
      | :pP#  |
    And the controller is now "unparked and still"
    And the state record holds "verdict" as "initialized"
    And the state record holds "park_record.state" as "void"

  Scenario: A start after a cut does not resume
    Given a client calls Park
    And the park ends
    And the controller's power is cut
    And the controller's power comes back
    And the command log is noted
    When a setup-page save reloads the service
    And 2 polling intervals pass
    Then the controller did not receive ":PO#" since the note

  Scenario: A record voided by motion refuses the resume
    Given a client calls Park
    And the park ends
    And the controller changes with:
      | field         | value |
      | keypad_move   | east  |
    And 2 polling intervals pass
    And the controller changes with:
      | field          | value |
      | commander_park | true  |
    And the controller's power is cut
    And the controller's power comes back
    When a client calls Unpark
    Then the request fails with INVALID_OPERATION
    And the error names "initialize"

  Scenario: Motion voids the record while the declination read does not decode
    Given a client calls Park
    And the park ends
    And the state record holds "park_record.state" as "holds"
    And the controller changes with:
      | field         | value    |
      | garbled_reads | [":GD#"] |
    When the controller changes with:
      | field       | value |
      | keypad_move | east  |
    Then the state record comes to hold "park_record.state" as "void"

  Scenario: A parked mount keeps its record while its right ascension read does not decode
    Given the configuration sets "mount.park.pose_tolerance.hour_angle_minutes" to "0.02"
    And the service restarts
    And a client is connected
    And a client calls Park
    And the park ends
    And the state record holds "park_record.state" as "holds"
    And the command log is noted
    And the controller changes with:
      | field         | value    |
      | garbled_reads | [":GR#"] |
    When the poll reads ":GS#" straight after a status read, then ticks again
    Then the state record holds "park_record.state" as "holds"

  Scenario: A record does not hold once the configured pose changes
    Given a client calls Park
    And the park ends
    When the configuration sets "mount.park.position" to "park_2"
    And a setup-page save reloads the service
    And a client is connected
    And a client calls the Action "ParkMatchesPowerUpPose"
    Then the answer holds:
      | key     | value |
      | matches | false |

  Scenario: A resume that finds the mount away from the recorded pose fails, the verdict latched
    Given a client calls Park
    And the park ends
    And the controller's power is cut
    And the controller changes with:
      | field       | value                                              |
      | stored_park | {"hour_angle_hours": 2.0, "declination_degrees": 10.0} |
    And the controller's power comes back
    When a client calls Unpark
    Then the request fails with INVALID_OPERATION
    And the state record holds "verdict" as "uninitialized"
    And the service log holds a warn line naming "recorded pose"

  Scenario: With the key unset ParkMatchesPowerUpPose reads false and a cut needs the operator
    Given the configuration sets "mount.park.resume_after_power_cut" to "false"
    And a setup-page save reloads the service
    And a client is connected
    And a client calls Park
    And the park ends
    When a client calls the Action "ParkMatchesPowerUpPose"
    Then the answer holds:
      | key                    | value |
      | matches                | false |
      | resume_after_power_cut | false |
