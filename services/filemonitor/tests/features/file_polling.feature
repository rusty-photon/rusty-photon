@serial
Feature: File content polling
  The safety monitor polls the monitored file at a configured interval.
  Changes to the file are reflected in subsequent safety evaluations.
  A poll whose read of the file waits, as a read of a file on a network
  share does while the share reconnects, holds up no answer: is_safe
  answers from the content last read. That content stands for the file
  for twice the polling interval after its read returned; older content,
  from a read that has not returned or from reads that fail, reads unsafe
  until a read returns again.

  Scenario: Polling detects file content changes
    Given case-insensitive matching
    And a contains rule with pattern "UPDATED" that evaluates to safe
    And a monitoring file containing "initial"
    And filemonitor is running with these rules and 1 second polling
    When I connect the device
    And the file content changes to "UPDATED"
    And I wait for the polling interval to elapse
    Then is_safe should return true

  @unix
  Scenario: is_safe answers from the content last read while a poll's read waits
    Given case-insensitive matching
    And a contains rule with pattern "OPEN" that evaluates to safe
    And a monitoring file containing "Roof Status: OPEN"
    And filemonitor is running with these rules and 10 second polling
    When I connect the device
    And the monitored file becomes a pipe that the next poll's read waits on
    Then is_safe should return true within 10 seconds

  @unix
  Scenario: Content older than twice the polling interval reads unsafe until a read returns
    Given case-insensitive matching
    And a contains rule with pattern "OPEN" that evaluates to safe
    And a monitoring file containing "Roof Status: OPEN"
    And filemonitor is running with these rules and 1 second polling
    When I connect the device
    And the monitored file becomes a pipe that the next poll's read waits on
    Then is_safe should become false within 10 seconds
    When the pipe delivers "Roof Status: OPEN"
    Then is_safe should become true within 10 seconds
