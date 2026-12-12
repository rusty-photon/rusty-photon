Feature: Connection Lifecycle
  The upbv2-driver binary opens its serial port and runs the read-only UPBv2
  handshake before it serves. `Connected = true` takes a session on that
  open port for the Switch or the ObservingConditions device, and
  `Connected = false` releases it and leaves the port open.

  A start that fails, as against a UPBv2 whose power is off, does not end
  the service. It serves both devices as not connected, and each
  `Connected = true` runs the start again: while the UPBv2 stays away the
  connect answers `NOT_CONNECTED` naming the port, and once the UPBv2 is
  powered it connects.

  Scenario: Switch device starts disconnected
    Given a running UPBv2 server
    Then the switch device should report disconnected

  Scenario: Switch device connects successfully
    Given a running UPBv2 server
    When I connect the switch device
    Then the switch device should report connected

  Scenario: Switch device disconnects successfully
    Given a running UPBv2 server
    When I connect the switch device
    And I disconnect the switch device
    Then the switch device should report disconnected

  Scenario: Switch device connect is idempotent
    Given a running UPBv2 server
    When I connect the switch device
    And I connect the switch device
    Then the switch device should report connected

  Scenario: Switch device disconnect is idempotent
    Given a running UPBv2 server
    When I connect the switch device
    And I disconnect the switch device
    And I disconnect the switch device
    Then the switch device should report disconnected

  Scenario: Switch device survives multiple connect-disconnect cycles
    Given a running UPBv2 server
    When I cycle the switch device connection 5 times
    Then the switch device should report disconnected

  Scenario: A service started with the UPBv2 unpowered serves both devices as not connected
    Given a running UPBv2 server whose UPBv2 is unpowered
    Then the switch device should report disconnected
    And the OC device should report disconnected

  Scenario: A read from a UPBv2 unpowered at start answers as not connected
    Given a running UPBv2 server whose UPBv2 is unpowered
    When I try to get switch 0 value
    Then the last error code should be NOT_CONNECTED

  Scenario: Connecting to an unpowered UPBv2 fails as not connected naming the port
    Given a running UPBv2 server whose UPBv2 is unpowered
    When I try to connect the switch device
    Then the last error code should be NOT_CONNECTED
    And the last error message should contain "/dev/mock"
    And the switch device should report disconnected

  Scenario: A UPBv2 powered after the service started connects on a client's connect
    Given a running UPBv2 server whose UPBv2 is unpowered
    When the UPBv2 is powered
    And I connect the switch device
    And I connect the OC device
    Then the switch device should report connected
    And the OC device should report connected

  Scenario: OC device starts disconnected
    Given a running UPBv2 server
    Then the OC device should report disconnected

  Scenario: OC device connects successfully
    Given a running UPBv2 server
    When I connect the OC device
    Then the OC device should report connected

  Scenario: OC device disconnects successfully
    Given a running UPBv2 server
    When I connect the OC device
    And I disconnect the OC device
    Then the OC device should report disconnected

  Scenario: OC device connect is idempotent
    Given a running UPBv2 server
    When I connect the OC device
    And I connect the OC device
    Then the OC device should report connected

  Scenario: OC device disconnect is idempotent
    Given a running UPBv2 server
    When I connect the OC device
    And I disconnect the OC device
    And I disconnect the OC device
    Then the OC device should report disconnected
