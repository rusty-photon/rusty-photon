@serial
Feature: Initialized and uninitialized
  A controller is judged uninitialized when a long-format :GD# reads
  exactly +90*00:00 or -90*00:00, or when :GC# reads the date not written
  since a power-up: 0/0/0, or 1/1/0 on VCP4-P02-08. Either sign decides
  alone. A short-format reply is never judged. The verdict latches until an initialization or a
  resume the driver ran completes, or the operator declares the controller
  initialized, and it is written to the state record, so a reload and a
  restart read it back.

  An uninitialized controller is refused every motion but the stops and
  the resume. One that is not parked and tracks has its tracking stopped
  with :RT9#: at a start, by the poll's first tick after a reconnect, and
  at the next tick when it appears mid-night.

  The uninitialized replies are rig2's VCP4-P02-22 at its power-up
  (P29000272O000039, 00:00:00, +90*00:00, 0/0/0), and with VCP4-P02-08
  seeded the AP1100's (00:00.0, +90*00:00, 1/1/0); what an uninitialized
  controller's right ascension does once its tracking stops is not on
  record, and the scenarios that read it run both ways.

  Scenario Outline: The <half> alone reads as uninitialized
    Given the controller is seeded with:
      | field               | value         |
      | firmware            | <firmware>    |
      | connections_answer  | long          |
      | initialized         | <initialized> |
      | date_set            | <date_set>    |
      | mount               | still         |
      | declination_degrees | <declination> |
    And a running ap-mount service
    And a client is connected
    When a client slews to right ascension 5.0 h and declination 20.0 degrees
    Then the request fails with INVALID_OPERATION
    And the error names "initialize"
    And the state record holds "verdict" as "uninitialized"

    Examples:
      | half                    | firmware    | initialized | date_set | declination |
      | declination at +90      | VCP4-P02-22 | false       | true     | 90.0        |
      | declination at -90      | VCP4-P02-22 | false       | true     | -90.0       |
      | date not set            | VCP4-P02-22 | true        | false    | 45.0        |
      | 1/1/0 date of P02-08    | VCP4-P02-08 | true        | false    | 45.0        |

  Scenario: A declination near the pole that is not exactly 90 with a date set is initialized
    Given the controller is seeded with:
      | field               | value       |
      | mount               | parked      |
      | declination_degrees | 89.99969    |
    And a running ap-mount service
    Then the state record holds "verdict" as "initialized"

  Scenario: A short-format pole reading is never judged
    A declination 1.1 arcseconds from the pole reads +90*00 in short
    format and +89*59:58.9 in long; the declination is read only after the
    connection's :U#, and the long reading decides.
    Given the controller is seeded with:
      | field               | value     |
      | connections_answer  | short     |
      | mount               | parked    |
      | declination_degrees | 89.999694 |
    When the service starts
    Then the controller received ":U#" before any ":GD#" since the note
    And the state record holds "verdict" as "initialized"

  Scenario Outline: Blind tracking is stopped by a start whichever way the right ascension goes
    Given the controller is seeded with:
      | field                           | value     |
      | ra_when_uninitialized_and_still | <ra>      |
    And the controller is "uninitialized and tracking"
    When the service starts
    Then the controller received ":RT9#" since the note
    And the controller is now "uninitialized and still"

    Examples:
      | ra         |
      | holds_zero |
      | advances   |

  Scenario: Blind tracking after a reconnect is stopped by the poll's first tick
    Given the controller is seeded with:
      | field               | value    |
      | auto_park           | false    |
      | mount               | tracking |
      | hour_angle_hours    | -2.0     |
      | declination_degrees | 20.0     |
    And a running ap-mount service
    And the command log is noted
    When the controller's power is cut
    And the controller's power comes back
    And 3 polling intervals pass
    Then the controller received ":RT9#" since the note
    And the controller is now "uninitialized and still"

  Scenario: A verdict found mid-night voids a slew in flight and stops the blind tracking
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And a client slews to right ascension 5.0 h and declination 20.0 degrees
    When the controller changes to "uninitialized and tracking"
    And 2 polling intervals pass
    Then Slewing reads "false"
    And the controller is now "uninitialized and still"

  Scenario: The verdict latches when the readings no longer show the signature
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    When the controller changes with:
      | field               | value |
      | date_set            | true  |
      | declination_degrees | 45.0  |
    And 2 polling intervals pass
    And a client calls Unpark
    Then the request fails with INVALID_OPERATION
    And the state record holds "verdict" as "uninitialized"

  Scenario: The verdict holds through a reload
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    When the controller changes with:
      | field    | value |
      | date_set | true  |
    And a setup-page save reloads the service
    Then the state record holds "verdict" as "uninitialized"

  Scenario: A record that says uninitialized keeps the verdict at a start whatever the controller reads
    Given the state record holds:
      """
      {"verdict": "uninitialized"}
      """
    And the controller is "parked"
    And a running ap-mount service
    And a client is connected
    When a client calls Unpark
    Then the request fails with INVALID_OPERATION
    And the error names "initialize"

  Scenario Outline: An uninitialized controller refuses <request> with nothing sent
    Given the controller is "uninitialized and still"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls <request>
    Then the request fails with INVALID_OPERATION
    And the error names "initialize"
    And the controller received nothing but reads since the note

    Examples: Slews and the sync
      | request            |
      | SlewToTargetAsync  |
      | SlewToTarget       |
      | SyncToTarget       |

    Examples: Park
      | request            |
      | Park               |

  Scenario: An uninitialized controller refuses a pulse and Tracking true
    Given the controller is "uninitialized and still"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client pulses north for 500 ms
    Then the request fails with INVALID_OPERATION
    When a client sets Tracking to "true"
    Then the request fails with INVALID_OPERATION
    And the controller received nothing but reads since the note

  Scenario: Tracking false on an uninitialized tracking controller sends :RT9#
    Given the controller is "uninitialized and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client sets Tracking to "false"
    Then the request succeeds
    And the controller is now "uninitialized and still"

  Scenario: AbortSlew on an uninitialized parked controller is refused, the park kept
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls AbortSlew
    Then the request fails with INVALID_WHILE_PARKED
    And the controller received nothing but reads since the note

  Scenario: Park of an uninitialized parked controller succeeds with nothing sent
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls Park
    Then the request succeeds
    And the controller received nothing but reads since the note
    And the service log holds a warn line naming "not moved"

  Scenario: Unpark of an uninitialized parked controller with no holding record names the initialization
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client calls Unpark
    Then the request fails with INVALID_OPERATION
    And the error names "initialize"
    And the controller received nothing but reads since the note

  Scenario: The operator's declaration clears a verdict the readings no longer support
    Given the state record holds:
      """
      {"verdict": "uninitialized"}
      """
    And the controller is "parked"
    And a running ap-mount service
    When the operator runs "declare_initialized" on the controller page with:
      | field     | value |
      | confirmed | on    |
    Then the controller page answers 303
    And the state record holds "verdict" as "initialized"
    And the controller received nothing but reads since the note

  Scenario: The declaration is refused while the controller reads the signature
    Given the controller is "uninitialized and parked"
    And a running ap-mount service
    When the operator runs "declare_initialized" on the controller page with:
      | field     | value |
      | confirmed | on    |
    Then the controller page answers 409
    And the state record holds "verdict" as "uninitialized"
