@wip @serial
Feature: Unpark
  Unpark of an initialized parked mount voids the park record, written
  before anything is sent, then sends :Q#, which ends the park, and :RT9#,
  which stops the tracking the quit resumes, and a status read confirms
  not parked and tracking stopped. It returns with AtPark false, Slewing
  false and Tracking false. A quit and not a park-off, because a powered
  controller already knows where it points. Unpark of a mount that is not
  parked sends nothing. Unpark during a park of the driver's is refused.

  Background:
    Given the controller is seeded with:
      | field              | value |
      | connections_answer | long  |

  Scenario: A parked mount is left unparked and not tracking
    Given the controller is "parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls Unpark
    Then the request succeeds
    And the controller received, in order, since the note:
      | frame |
      | :Q#   |
      | :RT9# |
    And the controller did not receive ":PO#" since the note
    And AtPark reads "false"
    And Slewing reads "false"
    And Tracking reads "false"
    And the controller is now "unparked and still"

  Scenario: A mount that is not parked is sent nothing
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls Unpark
    Then the request succeeds
    And the controller received nothing but reads since the note

  Scenario: The park record is voided before the quit
    Given the configuration sets "mount.park.resume_after_power_cut" to "true"
    And the state record holds:
      """
      {"verdict": "initialized", "park_record": {"state": "holds", "pose": "park_3"}}
      """
    And the controller is "parked"
    And a running ap-mount service
    And a client is connected
    When a client calls Unpark
    Then the request succeeds
    And the state record holds "park_record.state" as "void"

  Scenario: Unpark during a park of the driver's is refused and the park goes on
    Given the controller is seeded with:
      | field                   | value |
      | slew_degrees_per_second | 1.0   |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And a client calls Park
    When a client calls Unpark
    Then the request fails with INVALID_OPERATION
    And the error names "a park is in progress; AbortSlew first"
    And Slewing reads "true"
