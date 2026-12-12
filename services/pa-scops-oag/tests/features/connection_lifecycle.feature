Feature: Connection lifecycle
  The pa-scops-oag binary opens its serial port and runs the Scops OAG
  handshake before it serves. `Connected = true` takes a session on that
  open port for the focuser, and `Connected = false` releases it and leaves
  the port open.

  A start that fails, as against a Scops OAG whose power is off, does not
  end the service. It serves the focuser as not connected, and each
  `Connected = true` runs the start again: while the Scops OAG stays away
  the connect answers `NOT_CONNECTED` naming the port, and once the Scops
  OAG is powered it connects.

  Scenario: Device starts disconnected
    Given a running focuser service
    Then the device should be disconnected

  Scenario: Device connects successfully
    Given a running focuser service
    When I connect the device
    Then the device should be connected

  Scenario: Device disconnects after connect
    Given a running focuser service
    When I connect the device
    And I disconnect the device
    Then the device should be disconnected

  Scenario: Connecting an already-connected device is idempotent
    Given a running focuser service
    When I connect the device
    And I connect the device
    Then the device should be connected

  Scenario: A service started with the Scops OAG unpowered serves the focuser as not connected
    Given a running focuser service whose Scops OAG is unpowered
    Then the device should be disconnected

  Scenario: A read from a Scops OAG unpowered at start answers as not connected
    Given a running focuser service whose Scops OAG is unpowered
    When I try to read the position
    Then the operation should fail with not-connected

  Scenario: Connecting to an unpowered Scops OAG fails as not connected naming the port
    Given a running focuser service whose Scops OAG is unpowered
    When I try to connect the device
    Then the operation should fail with not-connected
    And the error message should contain "/dev/mock"
    And the device should be disconnected

  Scenario: A Scops OAG powered after the service started connects on a client's connect
    Given a running focuser service whose Scops OAG is unpowered
    When the Scops OAG is powered
    And I connect the device
    Then the device should be connected
    And the position should be 0
