Feature: Device connection lifecycle
  The safety monitor can be connected and disconnected.
  Connection requires the monitored file to exist.
  A connect waits for its read of the file, and the device reads
  disconnected until that read returns. A connect whose read waits holds
  up no other request.

  Scenario: Device starts disconnected
    Given a monitoring file containing "test content"
    And filemonitor is running
    Then the device should be disconnected

  Scenario: Device is connected after connect
    Given a monitoring file containing "test content"
    And filemonitor is running
    When I connect the device
    Then the device should be connected

  Scenario: Device is disconnected after connect then disconnect
    Given a monitoring file containing "test content"
    And filemonitor is running
    When I connect the device
    And I disconnect the device
    Then the device should be disconnected

  Scenario: Reconnection reloads file content
    Given a monitoring file containing "CLOSED"
    And a contains rule with pattern "OPEN" that evaluates to safe
    And a contains rule with pattern "CLOSED" that evaluates to unsafe
    And filemonitor is running with these rules
    When I connect the device
    Then is_safe should return false
    When the file content changes to "OPEN"
    And I disconnect the device
    And I connect the device
    Then is_safe should return true

  Scenario: Double disconnect is safe
    Given a monitoring file containing "test content"
    And filemonitor is running
    When I connect the device
    And I disconnect the device
    And I disconnect the device
    Then the device should be disconnected

  Scenario: Fail to connect when monitored file does not exist
    Given filemonitor is running and monitoring "/nonexistent/path/file.txt"
    When I try to connect the device
    Then connecting should fail with an error

  @unix
  Scenario: The server answers other requests while a connect's read waits
    Given case-insensitive matching
    And a contains rule with pattern "OPEN" that evaluates to safe
    And a monitoring pipe
    And filemonitor is running with these rules
    When a connect starts and its read waits on the pipe
    Then the device should report disconnected within 10 seconds
    When the pipe delivers "Roof Status: OPEN"
    Then the connect should succeed
    And is_safe should return true
