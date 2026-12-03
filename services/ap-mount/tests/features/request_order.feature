@serial
Feature: Request order and overlapping motion
  Requests reach the controller in the order they take the motion lock,
  and each one's wire sequence runs to its end under it. A park
  supersedes a slew; a second slew is refused; a park to the configured
  pose is joined by another Park; slews, syncs, tracking writes and pulses
  are refused while a park is in flight; Unpark is refused during any park
  of the driver's; AbortSlew cancels a slew or a park with :Q#, and on a
  parked mount answers INVALID_WHILE_PARKED with nothing sent. An abort
  that queues on the lock before a park is taken first.

  Background:
    Given the controller is seeded with:
      | field                   | value |
      | connections_answer      | long  |
      | slew_degrees_per_second | 1.0   |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected

  Scenario: A park supersedes a slew, stopping its goto with :Q#
    Given a client slews to right ascension 5.0 h and declination 20.0 degrees
    And the command log is noted
    When a client calls Park
    Then the request succeeds
    And the controller received, in order, since the note:
      | frame |
      | :Q#   |
      | :RT9# |
      | :Sd   |
      | :Sh   |
      | :MS#  |

  Scenario: A second slew while one runs is refused
    Given a client slews to right ascension 5.0 h and declination 20.0 degrees
    And the command log is noted
    When a client slews to right ascension 6.0 h and declination 25.0 degrees
    Then the request fails with INVALID_OPERATION
    And the error names "abort"
    And the controller received nothing but reads since the note

  Scenario: A Park joins a park to the configured pose already in flight, nothing sent
    Given a client calls Park
    And the command log is noted
    When a client calls Park
    Then the request succeeds
    And the controller received nothing but reads since the note

  Scenario Outline: <request> during a park to the configured pose is refused
    Given a client calls Park
    And the command log is noted
    When <request>
    Then the request fails with INVALID_OPERATION
    And the controller received nothing but reads since the note

    Examples: Slews, syncs and tracking writes
      | request                                                                  |
      | a client slews to right ascension 5.0 h and declination 20.0 degrees     |
      | a client syncs to right ascension 5.0 h and declination 20.0 degrees     |
      | a client sets Tracking to "true"                                         |

    @wip
    Examples: Pulses
      | request                                                                  |
      | a client pulses north for 500 ms                                         |

  @wip
  Scenario: N.I.N.A.'s park joins a park to the configured pose, its own pose unserved
    Given a client calls Park
    And the command log is noted
    When a client sends the CommandString ":Q"
    And a client sends the CommandString ":Sd+00*00:00.0"
    And a client sends the CommandString ":Sh-06:00:00.00"
    And a client sends the CommandString ":MS"
    Then the answer is "0"
    And the controller received nothing but reads since the note
    And the service log holds a info line naming "joined"

  Scenario: AbortSlew cancels a park with :Q#, leaving the mount still and not parked
    Given a client calls Park
    And the command log is noted
    When a client calls AbortSlew
    Then the request succeeds
    And the controller received ":Q#" since the note
    And the controller did not receive ":KA#" since the note

  Scenario: AbortSlew on an unparked mount at rest succeeds with nothing sent
    Given a client sets Tracking to "false"
    And the command log is noted
    When a client calls AbortSlew
    Then the request succeeds
    And the controller received nothing but reads since the note

  Scenario: An abort queued before a park is taken first, and the park then proceeds
    Given a client slews to right ascension 5.0 h and declination 20.0 degrees
    And the command log is noted
    When a client calls AbortSlew and then Park without waiting
    Then the controller received, in order, since the note:
      | frame |
      | :Q#   |
      | :RT9# |
      | :MS#  |
    And Slewing reads "true"
