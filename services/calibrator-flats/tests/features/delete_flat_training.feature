@serial
Feature: delete_flat_training removes training records
  delete_flat_training removes the records of the named filters at one
  binning, readout mode, gain and offset, a null filter naming a
  filterless train's record, or of every filter at them when it names
  none. It names the settings as train_flats and take_flats do,
  binning, readout_mode, gain and offset all required, but here they
  select records rather than describe the camera: null matches a record
  that names no such setting, and nothing is checked against the camera.
  The call reads and writes the provider's store alone: it calls nothing
  on rp and touches no device. The records go in one transaction, all or
  none: a named filter with no record at the settings fails the call
  naming it, and a call no record matches fails naming the train and the
  settings, so nothing is deleted by mistake and nothing is silently not
  deleted. The result names the settings and lists each record deleted.

  These scenarios seed the store before the provider starts, start all
  three processes (OmniSim, calibrator-flats, rp with the provider
  registered) and call the tools through rp's proxy. A dash in a seeded
  record's setting is null.

  Scenario: Naming a filter deletes its record at the settings and keeps the rest
    Given a running Alpaca simulator
    And the store holds these flat training records for train "main":
      | filter    | binning | readout_mode | gain | offset |
      | Luminance | 1x1     | Default      | -    | -      |
      | Red       | 1x1     | Default      | -    | -      |
      | Luminance | 2x2     | Default      | -    | -      |
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "delete_flat_training" with {"train_id": "main", "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null, "filters": ["Luminance"]}
    Then the tool call should succeed
    And the tool result "/train_id" should be "main"
    And the tool result "/binning" should be "1x1"
    And the tool result "/readout_mode" should be "Default"
    And the tool result "/deleted" should have 1 entries
    And the tool result "/deleted/0/filter" should be "Luminance"
    And the tool result "/deleted/0/bin_x" should be 1
    When the MCP client calls "get_flat_training" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/records" should have 2 entries
    And the tool result "/records/0/record/filter" should be "Luminance"
    And the tool result "/records/0/record/bin_x" should be 2
    And the tool result "/records/1/record/filter" should be "Red"

  # The records a camera without listed readout modes left behind: null
  # matches the readout mode they name, and the record trained in the
  # simulator's "Default" mode at the same gain and offset stays.
  Scenario: Naming no filter deletes every filter's record at the settings
    Given a running Alpaca simulator
    And the store holds these flat training records for train "main":
      | filter    | binning | readout_mode | gain | offset |
      | Luminance | 1x1     | -            | 30   | 30     |
      | Red       | 1x1     | -            | 30   | 30     |
      | Luminance | 1x1     | Default      | 30   | 30     |
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "delete_flat_training" with {"train_id": "main", "binning": "1x1", "readout_mode": null, "gain": 30, "offset": 30}
    Then the tool call should succeed
    And the tool result "/readout_mode" should be null
    And the tool result "/gain" should be 30
    And the tool result "/deleted" should have 2 entries
    And the tool result "/deleted/0/filter" should be "Luminance"
    And the tool result "/deleted/1/filter" should be "Red"
    When the MCP client calls "get_flat_training" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/records" should have 1 entries
    And the tool result "/records/0/record/readout_mode" should be "Default"

  # disconnect_device holds the camera out of rp, as a power map does all
  # day: the delete reads nothing of the camera.
  Scenario: Records are deleted while rp cannot read the camera
    Given a running Alpaca simulator
    And the store holds these flat training records for train "main":
      | filter    | binning | readout_mode | gain | offset |
      | Luminance | 1x1     | Default      | -    | -      |
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "disconnect_device" with {"device_id": "main-cam"}
    Then the tool call should succeed
    When the MCP client calls "delete_flat_training" with {"train_id": "main", "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/deleted" should have 1 entries

  # A train that took flats without a wheel and then through one keeps
  # both records at the same settings; null names the filterless one.
  Scenario: A null filter deletes a filterless train's record alone
    Given a running Alpaca simulator
    And the store holds these flat training records for train "main":
      | filter    | binning | readout_mode | gain | offset |
      | -         | 1x1     | Default      | -    | -      |
      | Luminance | 1x1     | Default      | -    | -      |
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "delete_flat_training" with {"train_id": "main", "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null, "filters": [null]}
    Then the tool call should succeed
    And the tool result "/deleted" should have 1 entries
    And the tool result "/deleted/0/filter" should be null
    When the MCP client calls "get_flat_training" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/records" should have 1 entries
    And the tool result "/records/0/record/filter" should be "Luminance"

  Scenario: A named filter with no record at the settings deletes nothing
    Given a running Alpaca simulator
    And the store holds these flat training records for train "main":
      | filter    | binning | readout_mode | gain | offset |
      | Luminance | 1x1     | Default      | -    | -      |
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "delete_flat_training" with {"train_id": "main", "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null, "filters": ["Luminance", "Red"]}
    Then the tool call should return an error
    And the error message should contain "train 'main' has no flat record for Red at 1x1, readout mode Default, gain none, offset none; nothing was deleted"
    When the MCP client calls "get_flat_training" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/records" should have 1 entries

  Scenario: A call no record matches is an error naming the train and the settings
    Given a running Alpaca simulator
    And the store holds these flat training records for train "main":
      | filter    | binning | readout_mode | gain | offset |
      | Luminance | 1x1     | Default      | -    | -      |
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "delete_flat_training" with {"train_id": "main", "binning": "2x2", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should return an error
    And the error message should contain "train 'main' has no flat record at 2x2, readout mode Default, gain none, offset none"
