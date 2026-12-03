@serial
Feature: PEM
  The status's tenth character (O off, P playback, R recording, E
  encoder) is served by the PemState Action. Every initialization, the
  operator's and the resume, turns playback on with :pP#, since the
  controller powers up with playback off, unless
  pem.playback_at_initialization is false. No connect turns PEM on or
  off, and the driver never sends :p# or :pR#. rig2's captured power-up
  status reads PEM off (P29000272O000039).

  @wip
  Scenario Outline: PemState reports <pem>
    Given the controller is seeded with:
      | field | value |
      | pem   | <pem> |
    And a running ap-mount service
    And a client is connected
    When a client calls the Action "PemState"
    Then the request succeeds
    And the answer holds:
      | key | value |
      | pem | <pem> |

    Examples:
      | pem       |
      | off       |
      | playback  |
      | recording |
      | encoder   |

  Scenario: A connect leaves PEM off as the power-up left it
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And the command log is noted
    When a client connects
    And 2 polling intervals pass
    Then the controller did not receive ":pP#" since the note
    And the controller did not receive ":p#" since the note

  @wip
  Scenario: An initialization turns playback on while the mount is unparked, before the park
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls the Action "InitializeController" with parameters:
      """
      {"source": "stored_park", "power_cycled": true, "at_pose": true}
      """
    Then the controller received, in order, since the note:
      | frame |
      | :PO#  |
      | :pP#  |
      | :KA#  |
    And PemState answers "playback"
