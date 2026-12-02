Feature: Connection lifecycle
  The dsd-fp2 binary opens its serial port and runs a `[GFRM]` handshake,
  which verifies the board identifies as `DeepSkyDad.FP2`, before it
  serves. `Connected = true` takes a session on that open port, and the
  cover and calibrator states read from the cache the handshake seeded
  and the poll refreshes. `Connected = false` releases the session and
  leaves the port open; a device that is not connected reports both
  states `Unknown`.

  A start that fails, as against a panel whose power is cut, does not end
  the service. It serves the panel as not connected, and each
  `Connected = true` runs the start again: while the panel stays away the
  connect answers `NOT_CONNECTED` naming the port, and once the panel is
  powered it connects.

  A panel that loses its power while the service runs reads disconnected
  while the transport reconnects to it. A connect meanwhile answers
  `NOT_CONNECTED` naming the port, so a connect that succeeds is one that
  reads back as connected. A client connected before the cut reads
  connected again once the panel answers, with no second connect.

  Scenario: Device starts disconnected
    Given a running FP2 service
    Then the device should report disconnected
    And cover_state should be Unknown
    And calibrator_state should be Unknown

  Scenario: Connecting reports connected and the cached panel state
    Given a running FP2 service
    When the device is connected
    Then the device should report connected
    And cover_state should eventually be Closed
    And calibrator_state should eventually be Off

  Scenario: Disconnecting reports disconnected and the states Unknown
    Given a running FP2 service
    When the device is connected
    And the device is disconnected
    Then the device should report disconnected
    And cover_state should be Unknown
    And calibrator_state should be Unknown

  Scenario: A service started with the panel unpowered serves it as not connected
    Given a running FP2 service whose panel is unpowered
    Then the device should report disconnected
    And cover_state should be Unknown
    And calibrator_state should be Unknown

  Scenario: Connecting to an unpowered panel fails as not connected and the service serves on
    Given a running FP2 service whose panel is unpowered
    When the device is connected and the call is captured
    Then the call should fail with a not-connected error naming the port /dev/mock
    And the device should report disconnected

  Scenario: A panel powered after the service started connects on a client's connect
    Given a running FP2 service whose panel is unpowered
    When the panel is powered
    And the device is connected
    Then the device should report connected
    And cover_state should eventually be Closed
    And calibrator_state should eventually be Off

  Scenario: A connect while a lost panel reconnects is refused, and the held session comes back
    Given a running FP2 service whose panel is powered from a switched output
    When the device is connected
    And the panel loses its power
    Then the device should eventually report disconnected
    When the device is connected and the call is captured
    Then the call should fail with a not-connected error naming the port /dev/mock
    When the panel is powered
    Then the device should eventually report connected
