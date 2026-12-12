Feature: Connection lifecycle
  The driver validates the hub before it serves it, and the validation is
  read-only: an identity request, a firmware request, one status frame.
  Nothing on the connect path switches an output or touches a heater.

  A start that fails does not end the service, whether the hub's power is
  off or the handshake refuses what answered. The service serves both
  devices as not connected, and each `Connected = true` runs the start
  again: while it still fails the connect answers `NOT_CONNECTED` naming
  the port and the cause, and once the hub is powered it connects.

  The identity reply must be the Advanced 3's, compared verbatim: another
  Gemini power box, Gemini's flat panel, or a device that answers without
  the Gemini prefix at all is refused by name. A first identity request
  that draws no reply is asked once more after two seconds. Firmware below
  3.0.8 is refused, naming the version read and the vendor's upgrade tool;
  3.0.8 and later connect. A hub left streaming by an earlier session cuts
  a frame short to answer, and the reply arrives glued to that frame; the
  driver reads the reply all the same. Line noise while the identity
  request waits, whether bytes that are not text or a streamed frame
  garbled past parsing, is skipped like any frame that is not the reply, and
  the start goes on.

  Each ASCOM device starts disconnected, connects and disconnects
  idempotently, and survives repeated cycles.

  Scenario: Switch device starts disconnected
    Given a running Gemini hub server
    Then the switch device should report disconnected

  Scenario: Switch device connects successfully
    Given a running Gemini hub server
    When I connect the switch device
    Then the switch device should report connected

  Scenario: Switch device disconnects successfully
    Given a running Gemini hub server
    When I connect the switch device
    And I disconnect the switch device
    Then the switch device should report disconnected

  Scenario: Switch device connect is idempotent
    Given a running Gemini hub server
    When I connect the switch device
    And I connect the switch device
    Then the switch device should report connected

  Scenario: Switch device disconnect is idempotent
    Given a running Gemini hub server
    When I connect the switch device
    And I disconnect the switch device
    And I disconnect the switch device
    Then the switch device should report disconnected

  Scenario: Switch device survives multiple connect-disconnect cycles
    Given a running Gemini hub server
    When I cycle the switch device connection 5 times
    Then the switch device should report disconnected

  Scenario: OC device starts disconnected
    Given a running Gemini hub server
    Then the OC device should report disconnected

  Scenario: OC device connects successfully
    Given a running Gemini hub server
    When I connect the OC device
    Then the OC device should report connected

  Scenario: OC device disconnects successfully
    Given a running Gemini hub server
    When I connect the OC device
    And I disconnect the OC device
    Then the OC device should report disconnected

  Scenario: OC device connect is idempotent
    Given a running Gemini hub server
    When I connect the OC device
    And I connect the OC device
    Then the OC device should report connected

  Scenario: OC device disconnect is idempotent
    Given a running Gemini hub server
    When I connect the OC device
    And I disconnect the OC device
    And I disconnect the OC device
    Then the OC device should report disconnected

  Scenario: Connecting leaves every output as the hub was found
    Given a running Gemini hub server with the switch connected
    When I wait for the switch data to be available
    Then switch 1 boolean should be true
    And switch 4 boolean should be true
    And switch 5 boolean should be true
    And switch 10 boolean should be true
    And switch 11 value should be 100.0
    And switch 15 value should be 1.0

  Scenario: Firmware 3.0.9 connects
    Given a running Gemini hub server with firmware 309 and the switch connected
    Then the switch device should report connected

  Scenario: Firmware 3.0.8, the oldest accepted, connects
    Given a running Gemini hub server with firmware 308 and the switch connected
    Then the switch device should report connected

  Scenario: A service started with the hub unpowered serves both devices as not connected
    Given a running Gemini hub server whose hub is unpowered
    Then the switch device should report disconnected
    And the OC device should report disconnected

  Scenario: A read from a hub unpowered at start answers as not connected
    Given a running Gemini hub server whose hub is unpowered
    When I try to get switch 1 value
    Then the last error code should be NOT_CONNECTED

  Scenario: Connecting to an unpowered hub fails as not connected naming the port
    Given a running Gemini hub server whose hub is unpowered
    When I try to connect the switch device
    Then the last error code should be NOT_CONNECTED
    And the last error message should contain "/dev/mock"
    And the switch device should report disconnected

  Scenario: A hub powered after the service started connects on a client's connect
    Given a running Gemini hub server whose hub is unpowered
    When the hub is powered
    And I connect the switch device
    And I connect the OC device
    Then the switch device should report connected
    And the OC device should report connected

  Scenario: Firmware 3.0.7 is refused at a connect naming the version read and the upgrade tool
    Given a running Gemini hub server whose hub has firmware 307
    When I try to connect the switch device
    Then the last error code should be NOT_CONNECTED
    And the last error message should contain "3.0.7"
    And the last error message should contain "FirmwareUpgradeTool"
    And the switch device should report disconnected

  Scenario: Gemini's flat panel on the port is served not connected and refused by name
    Given a running Gemini hub server whose identity reply is "GeminiFlatPanelV3"
    Then the switch device should report disconnected
    And the OC device should report disconnected
    When I try to connect the OC device
    Then the last error code should be NOT_CONNECTED
    And the last error message should contain "flat panel"
    And the last error message should contain "GeminiFlatPanelV3"
    And the OC device should report disconnected

  Scenario: Another Gemini power box is refused as not the Advanced 3
    Given a running Gemini hub server whose identity reply is "GeminiPowerBoxMiniV2"
    When I try to connect the switch device
    Then the last error code should be NOT_CONNECTED
    And the last error message should contain "not the Advanced 3"

  Scenario: An unknown identity is quoted as it answered
    Given a running Gemini hub server whose identity reply is "SomethingElse"
    When I try to connect the switch device
    Then the last error code should be NOT_CONNECTED
    And the last error message should contain "*HSomethingElse#"

  Scenario: A device that never sends a Gemini identity is reported as no identity reply on the port
    Given a running Gemini hub server whose identity reply is "raw:HELLO#"
    When I try to connect the switch device
    Then the last error code should be NOT_CONNECTED
    And the last error message should contain "no Gemini identity reply on /dev/mock"

  Scenario: An ignored first identity request is asked once more and the hub connects
    Given a running Gemini hub server with an ignored first identity request and the switch connected
    Then the switch device should report connected

  Scenario: A hub still streaming from an earlier session connects, its cut-short frames notwithstanding
    Given a running Gemini hub server with a hub still streaming from an earlier session and cutting frames short to answer and the switch connected
    When I wait for the switch data to be available
    Then the switch device should report connected
    And switch 17 value should be 12.2
    When I set switch 2 boolean to false
    Then switch 2 boolean should be false

  Scenario Outline: Line noise while the identity request waits leaves the start unharmed: <noise>
    Given a running Gemini hub server with "<bytes>" on the line ahead of the identity reply and the switch connected
    Then the switch device should report connected

    Examples:
      | noise                                         | bytes        |
      | bytes that are not text, glued to the reply   | %FF%FE       |
      | bytes that are not text, framed on their own  | %FF%FE#      |
      | a streamed frame with a byte that is not text | *G1111D%FF1# |
      | a streamed frame that does not parse          | *G11X1D#     |
