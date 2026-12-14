@serial
Feature: The flats tools under rp's train lease
  train_flats and take_flats run under one of rp's train leases on their
  train, from their first call to rp to the end of their cleanup, so that
  no other workflow captures through the train's camera, moves its
  filter wheel or opens its cover between two of the run's frames
  (docs/services/calibrator-flats.md § The train lease).

  A call that names a lease_id runs under its caller's lease: every call
  the run makes on the train carries it, the run takes no lease of its
  own, and the lease stays the caller's. A call without one takes a
  lease of its own on the train first, under the holder
  "calibrator-flats", claiming no mount, and releases it after the
  cleanup. Another workflow's lease on a device of the train refuses
  that acquire at once, naming the lease, before anything moves.

  The unsafe transition ends every lease, and flats are taken while
  conditions are unsafe. A run of its own lease takes it again under a
  fresh id and goes on. A run under its caller's lease ends at the
  refusal of its next call, after the cleanup has turned the panel off,
  with a tool error that carries rp's refusal.

  A scenario's tool arguments name the lease the scenario took for a
  caller as the string "the held lease", and the simulator camera's
  settings: its one readout mode, "Default", and gain and offset null,
  since it has neither. Fifty simulator flats take well
  over a minute, so a run of twenty is still taking flats seconds after
  its panel lights.

  Scenario: A run of its own holds its train under a lease of calibrator-flats, claiming no mount, and gives it back
    Given a running Alpaca simulator
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    When a second MCP client starts "take_flats" with {"train_id": "main", "count": 10, "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null} in the background
    Then rp lists a train lease held by "calibrator-flats" on train "main", claiming no mount, within 20 seconds
    When the background run answers
    Then the tool call should succeed
    And the tool result "/total_frames" should be 10
    And rp lists no train lease held by "calibrator-flats" within 10 seconds

  Scenario: A run whose train another workflow's lease holds is refused naming that lease, and nothing moves
    Given a running Alpaca simulator
    And the cover starts open
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    And the workflow "guide-darks" holds rp's train lease on train "main"
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should return an error
    And the error message should contain "is held by lease"
    And the error message should contain "(guide-darks)"
    And the cover should be open
    And the calibrator panel should be off
    And rp lists no train lease held by "calibrator-flats" within 5 seconds

  Scenario: A run under its caller's lease makes its calls under it and leaves the lease the caller's
    Given a running Alpaca simulator
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    And the workflow "night" holds rp's train lease on train "main"
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null, "lease_id": "the held lease"}
    Then the tool call should succeed
    And the tool result "/trained" should have 1 entries
    And rp lists a train lease held by "night" on train "main", claiming no mount, within 5 seconds
    And rp lists no train lease held by "calibrator-flats" within 5 seconds

  Scenario: A run of its own takes its lease again after the unsafe transition and takes every flat
    Given a running Alpaca simulator
    And a safety monitor on the simulator
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    When a second MCP client starts "take_flats" with {"train_id": "main", "count": 20, "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null} in the background
    And the calibrator panel is lit
    And the safety monitor reports unsafe
    And the safety status reports overall "unsafe" within 5 seconds
    And the background run answers
    Then the tool call should succeed
    And the tool result "/total_frames" should be 20
    And rp lists no train lease held by "calibrator-flats" within 10 seconds

  Scenario: A run under its caller's lease ends at the unsafe transition with rp's refusal, its panel off
    Given a running Alpaca simulator
    And a safety monitor on the simulator
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    Given the workflow "night" holds rp's train lease on train "main"
    When a second MCP client starts "take_flats" with {"train_id": "main", "count": 20, "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null, "lease_id": "the held lease"} in the background
    And the calibrator panel is lit
    And the safety monitor reports unsafe
    And the safety status reports overall "unsafe" within 5 seconds
    And the background run answers
    Then the tool call should return an error
    And the error message should contain "is not held: ended at the unsafe transition"
    And the calibrator panel should be off
