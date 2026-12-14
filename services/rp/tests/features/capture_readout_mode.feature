@serial
Feature: Capture switches the camera into the readout mode a call names
  `capture` takes an optional `readout_mode`: an integer, the index into
  the camera's `ReadoutModes`, or a string, the name of one of its
  entries, matched exactly. It is resolved against the list read when
  the camera connected before anything is written: a name the list does
  not hold, and an index outside it, are each a parameter error, and
  nothing is exposed.

  The readout mode is the first thing the capture writes, ahead of the
  binning and the gain, because a mode can re-initialize a camera and
  change the sensor the binning describes. A camera already in the mode
  is not written to; otherwise `ReadoutMode` is written and read back.
  A driver that does not implement `ReadoutMode` fails a capture that
  names one, with a tool error naming the property. A call that names no
  readout mode leaves the camera in the mode it is in, and the exposure
  document records the mode read once the frame is ready.

  The simulated camera these scenarios capture through lists the
  readout modes "Normal" and "High Gain", and records the mode each
  exposure started in. The plain simulated camera lists none.

  See docs/services/rp.md § Capture Tool Details, "Readout mode".

  Scenario: A capture naming a readout mode by name exposes in it and records it
    Given rp is running with the simulated camera in readout modes "Normal" and "High Gain"
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms in readout mode "High Gain"
    And I fetch the document for the captured document_id
    Then the tool call should succeed
    And the document at "/readout_mode" should be the JSON 1
    And the document field "readout_mode_name" should be "High Gain"
    And the simulated camera's last exposure should have been in readout mode 1

  Scenario: A capture naming a readout mode by index exposes in it
    Given rp is running with the simulated camera in readout modes "Normal" and "High Gain"
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms in readout mode 1
    Then the tool call should succeed
    And the simulated camera's last exposure should have been in readout mode 1

  Scenario: A capture that names no readout mode keeps the mode the last capture left
    Given rp is running with the simulated camera in readout modes "Normal" and "High Gain"
    And the MCP client has captured with camera "sim-cam" for 100 ms in readout mode "High Gain"
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms
    And I fetch the document for the captured document_id
    Then the tool call should succeed
    And the document field "readout_mode_name" should be "High Gain"
    And the simulated camera's last exposure should have been in readout mode 1

  Scenario: A readout mode the camera does not list exposes nothing
    Given rp is running with the simulated camera in readout modes "Normal" and "High Gain"
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms in readout mode "Turbo"
    Then the tool call should return an error
    And the error message should contain "is not one of this camera's readout modes (0: Normal, 1: High Gain)"
    And the simulated camera should have started no exposure

  Scenario: A readout mode index past the camera's list exposes nothing
    Given rp is running with the simulated camera in readout modes "Normal" and "High Gain"
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms in readout mode 2
    Then the tool call should return an error
    And the error message should contain "readout mode 2 is outside this camera's readout modes"
    And the simulated camera should have started no exposure

  Scenario: A readout mode on a camera without readout modes fails, naming the property
    Given rp is running with the simulated camera
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms in readout mode 1
    Then the tool call should return an error
    And the error message should contain "does not implement ReadoutMode"
    And the simulated camera should have started no exposure
