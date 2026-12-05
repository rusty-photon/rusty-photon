@serial
Feature: Initialization
  Initialization is an operator's act, never a connect's: the controller
  page and the InitializeController Action, each taking the operator's
  assertions (source, power_cycled, at_pose) as its input. Under the
  motion lock, after a fresh status read, it writes the clock from one
  host instant (:SG, then :SC, then :SL), the site (:St, :Sg, read back
  within 1 arcsecond), the pointing (from the stored park :PO# then :RT9#;
  from a named pose :Sr, :Sd, :CM# then :RT9#), PEM (:pP#, unless
  pem.playback_at_initialization is false), and parks with :KA#. A status
  read then confirms parked, tracking stopped and PEM as set, and :GD# no
  longer the signature. It leaves the mount parked.

  Each refusal sends nothing. The uninitialized controller is rig2's
  captured power-up (VCP4-P02-22); the state after :PO# is rig2's capture
  after APCC's park-off.

  Scenario: An initialization from the stored park writes clock, site, park-off, PEM and park, in order
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls the Action "InitializeController" with parameters:
      """
      {"source": "stored_park", "power_cycled": true, "at_pose": true}
      """
    Then the request succeeds
    And the answer holds:
      | key          | value       |
      | initialized  | true        |
      | source       | stored_park |
      | pem_playback | true        |
      | parked       | true        |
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
      | :KA#  |
    And the controller is now "parked"
    And the state record holds "verdict" as "initialized"

  Scenario Outline: An initialization from <pose> calibrates there with :CM# and parks
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls the Action "InitializeController" with parameters:
      """
      {"source": "<pose>", "power_cycled": true, "at_pose": true}
      """
    Then the request succeeds
    And the controller received, in order, since the note:
      | frame |
      | :SG   |
      | :SC   |
      | :SL   |
      | :St   |
      | :Sg   |
      | :Sr   |
      | :Sd   |
      | :CM#  |
      | :RT9# |
      | :pP#  |
      | :KA#  |
    And the controller did not receive ":PO#" since the note
    And the controller is now "parked"

    Examples:
      | pose   |
      | park_1 |
      | park_2 |
      | park_3 |
      | park_4 |
      | park_5 |

  Scenario: PEM configured off leaves out :pP#
    Given the configuration sets "mount.pem.playback_at_initialization" to "false"
    And the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls the Action "InitializeController" with parameters:
      """
      {"source": "stored_park", "power_cycled": true, "at_pose": true}
      """
    Then the request succeeds
    And the controller did not receive ":pP#" since the note

  Scenario Outline: An initialization is refused when <why>, nothing sent
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls the Action "InitializeController" with parameters:
      """
      <parameters>
      """
    Then the request fails with INVALID_OPERATION
    And the error names "<named>"
    And the controller received nothing but reads since the note

    Examples:
      | why                         | parameters                                                          | named        |
      | power_cycled is not true    | {"source": "stored_park", "power_cycled": false, "at_pose": true}   | power_cycled |
      | at_pose is not true         | {"source": "park_3", "power_cycled": true, "at_pose": false}        | at_pose      |

  Scenario: Malformed parameters are an invalid value
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls the Action "InitializeController" with parameters:
      """
      {"source": "park_9", "power_cycled": true, "at_pose": true}
      """
    Then the request fails with INVALID_VALUE

  Scenario: An initialized controller is refused an initialization
    Given the controller is "parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls the Action "InitializeController" with parameters:
      """
      {"source": "park_3", "power_cycled": true, "at_pose": true}
      """
    Then the request fails with INVALID_OPERATION
    And the controller received nothing but reads since the note

  Scenario: From the stored park a controller that does not read parked is refused
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    And the controller changes to "uninitialized and still"
    And the command log is noted
    When a client calls the Action "InitializeController" with parameters:
      """
      {"source": "stored_park", "power_cycled": true, "at_pose": true}
      """
    Then the request fails with INVALID_OPERATION
    And the error names "parked"
    And the controller received nothing but reads since the note

  Scenario: The controller page initializes with its boxes ticked and redirects to the outcome
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When the operator runs "initialize" on the controller page with:
      | field        | value  |
      | source       | park_3 |
      | power_cycled | on     |
      | at_pose      | on     |
    Then the controller page answers 303
    And the controller is now "parked"
    And the state record holds "verdict" as "initialized"

  Scenario: The controller page refuses an unticked box with 422
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When the operator runs "initialize" on the controller page with:
      | field        | value  |
      | source       | park_3 |
      | power_cycled | on     |
    Then the controller page answers 422
    And the controller received nothing but reads since the note

  Scenario: The controller page refuses an unticked power-cycle box with 422
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And the command log is noted
    When the operator runs "initialize" on the controller page with:
      | field   | value  |
      | source  | park_3 |
      | at_pose | on     |
    Then the controller page answers 422
    And the controller received nothing but reads since the note

  Scenario: A sequence that fails at the site's read-back stops there, the verdict latched
    The controller answers 1 to the site's writes and keeps its own site,
    30 degrees north, so the read-back finds the site unwritten.
    Given the controller is seeded with:
      | field                 | value |
      | site_latitude_degrees | 30.0  |
      | ignore_site_writes    | true  |
    And the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls the Action "InitializeController" with parameters:
      """
      {"source": "park_3", "power_cycled": true, "at_pose": true}
      """
    Then the request fails with INVALID_OPERATION
    And the error names "site"
    And the controller received, in order, since the note:
      | frame |
      | :SG   |
      | :SC   |
      | :SL   |
      | :St   |
      | :Sg   |
      | :Gt#  |
    And the controller did not receive ":Sr" since the note
    And the controller did not receive ":CM#" since the note
    And the controller did not receive ":KA#" since the note
    And the state record holds "verdict" as "uninitialized"
