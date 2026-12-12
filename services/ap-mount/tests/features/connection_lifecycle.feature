@serial
Feature: Firmware gate, handshake, start and shutdown
  The link opens at start, before the HTTP listener binds, and stays open
  until shutdown. The handshake reads and nothing else: the buffer clear,
  :V# and the firmware gate, :GR# (and on a short reply :U#, once, then
  :GR# again), and the reads that fill the state. A second short :GR#
  fails the start when the :GD# after it answers short too; when the :GD#
  answers long, the short reply is the controller's, not the port's:
  VCP4-P02-08 answers its uninitialized right ascension short whatever
  the port's format. The gate serves a
  GTOCP4, GTOCP5 or GTOCP6 on the P02 firmware line and fails the start
  naming any other reply. Connected acquires and releases a session and
  sends nothing. A dropped link is retried every 5 s, and each reconnect
  runs the handshake again, reads only, and judges the controller again.

  A start that fails does not end the service, whether the controller is
  unreachable or the handshake refuses what answered. The service serves
  the mount as not connected, and each Connected = true runs the start
  again, its own work included: while it still fails the connect answers
  NOT_CONNECTED naming the link and the cause, and once the controller
  answers it connects. Nothing retries in the background before that
  connect.

  Scenario: A GTOCP4 on P02 firmware is served
    Given the controller is seeded with:
      | field    | value       |
      | firmware | VCP4-P02-22 |
    When the service starts
    Then Connected reads "false"
    And the controller received "#" since the note
    And the controller received ":V#" since the note

  Scenario Outline: A controller off the P02 line is served not connected, and a connect is refused naming its reply
    Given the controller is seeded with:
      | field    | value      |
      | firmware | <firmware> |
    When the service starts
    Then Connected reads "false"
    When a client connects
    Then the request fails with NOT_CONNECTED
    And the error names "<firmware>"
    And Connected reads "false"

    Examples:
      | firmware    |
      | VCP4-P01-14 |
      | V2          |
      | VCP3-P02-17 |

  Scenario Outline: A GTOCP5 and a GTOCP6 on P02 firmware are served
    Given the controller is seeded with:
      | field    | value      |
      | firmware | <firmware> |
    When the service starts
    Then Connected reads "false"

    Examples:
      | firmware    |
      | VCP5-P02-19 |
      | VCP6-P02-22 |

  Scenario: A connection that answers short is sent one :U# and read again in long format
    Given the controller is seeded with:
      | field               | value |
      | connections_answer  | short |
    When the service starts
    Then the controller received, in order, since the note:
      | frame |
      | :GR#  |
      | :U#   |
      | :GR#  |
    And the controller received ":U#" once since the note

  Scenario: A VCP4-P02-08 at its power-up, its right ascension short after :U#, is served as uninitialized
    Given the controller is seeded with:
      | field               | value       |
      | firmware            | VCP4-P02-08 |
      | connections_answer  | short       |
      | initialized         | false       |
      | mount               | parked      |
    When the service starts
    Then the controller received, in order, since the note:
      | frame |
      | :GR#  |
      | :U#   |
      | :GR#  |
      | :GD#  |
    And the controller received ":U#" once since the note
    And the state record holds "verdict" as "uninitialized"

  Scenario: A VCP4-P02-08 uninitialized and still, its short right ascension advancing, is served as uninitialized
    Given the controller is seeded with:
      | field                           | value       |
      | firmware                        | VCP4-P02-08 |
      | connections_answer              | short       |
      | initialized                     | false       |
      | mount                           | still       |
      | ra_when_uninitialized_and_still | advances    |
      | hour_angle_hours                | 2.0         |
    When the service starts
    Then the controller received ":U#" once since the note
    And the state record holds "verdict" as "uninitialized"

  Scenario: A connection still short after :U# fails the start, and a connect is refused naming it
    Given the controller is seeded with:
      | field               | value |
      | connections_answer  | short |
      | long_format_ignored | true  |
    When the service starts
    And a client connects
    Then the request fails with NOT_CONNECTED
    And the error names "short format"

  Scenario: A connection still short after :U# fails the start though its right ascension reads 00:00.0
    Given the controller is seeded with:
      | field               | value       |
      | firmware            | VCP4-P02-08 |
      | connections_answer  | short       |
      | long_format_ignored | true        |
      | initialized         | false       |
      | mount               | parked      |
    When the service starts
    And a client connects
    Then the request fails with NOT_CONNECTED
    And the error names "short format (00:00.0) after :U#"

  Scenario: A controller unreachable at start is served not connected, and nothing opens its link before a connect
    Given the controller is seeded with:
      | field | value   |
      | link  | dropped |
    When the service starts
    Then Connected reads "false"
    When the controller becomes reachable
    And 7 seconds pass
    Then the controller did not receive "#" since the note
    And Connected reads "false"

  Scenario: A connect to an unreachable controller is refused naming the link
    Given the controller is seeded with:
      | field | value   |
      | link  | dropped |
    When the service starts
    And a client connects
    Then the request fails with NOT_CONNECTED
    And the error names "tcp://simulator.invalid:23"
    And Connected reads "false"

  Scenario: The controller page's stop starts a controller unreachable at start and halts it
    Given the controller is seeded with:
      | field | value   |
      | link  | dropped |
      | mount | slewing |
    When the service starts
    And the controller becomes reachable
    And the operator runs "stop" on the controller page
    Then the controller page answers 303
    And the controller received ":V#" since the note
    And the controller received ":Q#" since the note
    And the controller received ":RT9#" since the note

  Scenario: A controller that answers after the start is connected at a client's connect
    Given the controller is seeded with:
      | field | value   |
      | link  | dropped |
    When the service starts
    And a client connects
    And the controller becomes reachable
    And a client connects
    Then the request succeeds
    And Connected reads "true"
    And the controller received ":V#" since the note

  Scenario: A connection that answers long is sent no :U#
    Given the controller is seeded with:
      | field               | value |
      | connections_answer  | long  |
    When the service starts
    Then the controller did not receive ":U#" since the note

  Scenario: A connect and a disconnect send nothing
    Given a running ap-mount service
    And the command log is noted
    When a client connects
    And a client disconnects
    Then the controller received nothing but reads since the note

  Scenario: The reconnect's handshake reads and sends :U# again on its new connection
    Given the controller is seeded with:
      | field               | value |
      | connections_answer  | short |
    And a running ap-mount service
    And the command log is noted
    When the link drops and comes back
    And 2 polling intervals pass
    Then the controller received nothing but reads since the note
    And the controller received ":U#" once since the note

  Scenario: Requests during an outage answer the retryable reconnecting error
    Given a running ap-mount service
    And a client is connected
    When the link drops
    And a client reads Tracking
    Then the request fails, naming "reconnecting"

