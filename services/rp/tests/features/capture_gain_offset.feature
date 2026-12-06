@serial
Feature: Capture writes the gain and the offset a call names
  `capture` takes an optional `gain` and an optional `offset`, integers
  written to the camera's `Gain` and `Offset` as the driver takes them:
  the value, or, for a driver in ASCOM's gain-index mode, the index into
  its `Gains` list. They are written after the frame geometry, the gain
  first, and each is then read back. A read that fails, or reads back
  another value, fails the capture before anything is exposed, as a
  binning read back does: a frame at a gain nobody asked for would be
  recorded as the one asked for.

  A driver that does not implement the property fails a capture that
  names it, with a tool error naming the property, and a value the
  driver refuses fails the capture with the driver's error. A call that
  names neither writes neither: the camera keeps what the last client
  left on it, and the exposure document records what was read.

  The writes belong to the geometry phase, before `exposure_started`, so
  a refused gain or offset exposes nothing.

  The simulated camera these scenarios capture through keeps a gain and
  an offset from 0 to 1,000 and reports what it holds. The simulator's
  camera implements neither.

  See docs/services/rp.md § Capture Tool Details, "Gain and offset".

  Scenario: A capture at a named gain and offset exposes at them and records them
    Given rp is running with the simulated camera
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms at gain 30 and offset 10
    And I fetch the document for the captured document_id
    Then the tool call should succeed
    And the document field "gain" should be the number 30
    And the document field "offset" should be the number 10
    And the simulated camera's last exposure should have been at gain 30 and offset 10

  Scenario: A capture that names neither keeps the gain and offset the last client left
    Given rp is running with the simulated camera
    And the MCP client has captured with camera "sim-cam" for 100 ms at gain 30 and offset 10
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms
    And I fetch the document for the captured document_id
    Then the tool call should succeed
    And the document field "gain" should be the number 30
    And the document field "offset" should be the number 10
    And the simulated camera's last exposure should have been at gain 30 and offset 10

  Scenario: A gain the driver refuses fails the capture before anything is exposed
    Given rp is running with the simulated camera
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms at gain 2000 and offset 10
    Then the tool call should return an error
    And the error message should contain "failed to set gain 2000"
    And the simulated camera should have started no exposure

  Scenario: An offset the driver refuses fails the capture before anything is exposed
    Given rp is running with the simulated camera
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms at gain 30 and offset 2000
    Then the tool call should return an error
    And the error message should contain "failed to set offset 2000"
    And the simulated camera should have started no exposure

  Scenario: A capture naming a gain on a camera without one fails, naming the property
    Given a running Alpaca simulator
    And rp is running with a capture rig and naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 100 ms at gain 30
    Then the tool call should return an error
    And the error message should contain "does not implement Gain"

  Scenario: A capture naming an offset on a camera without one fails, naming the property
    Given a running Alpaca simulator
    And rp is running with a capture rig and naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 100 ms at offset 10
    Then the tool call should return an error
    And the error message should contain "does not implement Offset"
