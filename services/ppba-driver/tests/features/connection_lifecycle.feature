Feature: Connection Lifecycle
  The ppba-driver binary opens its serial port and runs the PPBA handshake
  before it serves. `Connected = true` takes a session on that open port
  for the Switch or the ObservingConditions device, and `Connected = false`
  releases it and leaves the port open.

  A start that fails, as against a PPBA whose power is off, does not end
  the service. It serves both devices as not connected, and each
  `Connected = true` runs the start again: while the PPBA stays away the
  connect answers `NOT_CONNECTED` naming the port, and once the PPBA is
  powered it connects.

  Scenario: Switch device starts disconnected
    Given a running PPBA server
    Then the switch device should report disconnected

  Scenario: Switch device connects successfully
    Given a running PPBA server
    When I connect the switch device
    Then the switch device should report connected

  Scenario: Switch device disconnects successfully
    Given a running PPBA server
    When I connect the switch device
    And I disconnect the switch device
    Then the switch device should report disconnected

  Scenario: Switch device connect is idempotent
    Given a running PPBA server
    When I connect the switch device
    And I connect the switch device
    Then the switch device should report connected

  Scenario: Switch device disconnect is idempotent
    Given a running PPBA server
    When I connect the switch device
    And I disconnect the switch device
    And I disconnect the switch device
    Then the switch device should report disconnected

  Scenario: Switch device survives multiple connect-disconnect cycles
    Given a running PPBA server
    When I cycle the switch device connection 5 times
    Then the switch device should report disconnected

  Scenario: A service started with the PPBA unpowered serves both devices as not connected
    Given a running PPBA server whose PPBA is unpowered
    Then the switch device should report disconnected
    And the OC device should report disconnected

  Scenario: A read from a PPBA unpowered at start answers as not connected
    Given a running PPBA server whose PPBA is unpowered
    When I try to get switch 0 value
    Then the last error code should be NOT_CONNECTED

  Scenario: Connecting to an unpowered PPBA fails as not connected naming the port
    Given a running PPBA server whose PPBA is unpowered
    When I try to connect the switch device
    Then the last error code should be NOT_CONNECTED
    And the last error message should contain "/dev/mock"
    And the switch device should report disconnected

  Scenario: A PPBA powered after the service started connects on a client's connect
    Given a running PPBA server whose PPBA is unpowered
    When the PPBA is powered
    And I connect the switch device
    And I connect the OC device
    Then the switch device should report connected
    And the OC device should report connected

  Scenario: OC device starts disconnected
    Given a running PPBA server
    Then the OC device should report disconnected

  Scenario: OC device connects successfully
    Given a running PPBA server
    When I connect the OC device
    Then the OC device should report connected

  Scenario: OC device disconnects successfully
    Given a running PPBA server
    When I connect the OC device
    And I disconnect the OC device
    Then the OC device should report disconnected

  Scenario: OC device connect is idempotent
    Given a running PPBA server
    When I connect the OC device
    And I connect the OC device
    Then the OC device should report connected

  Scenario: OC device disconnect is idempotent
    Given a running PPBA server
    When I connect the OC device
    And I disconnect the OC device
    And I disconnect the OC device
    Then the OC device should report disconnected
