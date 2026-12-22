@serial
Feature: Flat-field tools served through rp
  calibrator-flats is a tool provider: rp dials it at startup, merges
  train_flats, take_flats, get_flat_training and delete_flat_training
  into its catalog, and proxies calls to it. Every tool takes a
  train_id. train_flats, take_flats and get_flat_training resolve the
  train's camera, filter wheel and cover calibrator through rp's own
  get_train_info, and the provider then drives the rig by calling rp's
  primitive tools as an MCP client; delete_flat_training reads and
  writes the provider's store alone (delete_flat_training.feature). train_flats learns the exposure and
  panel brightness that produce a 50 % flat per filter and writes a
  record per converged filter; an unconverged filter is reported in
  the result and writes nothing. take_flats checks every requested
  filter against the store before touching anything and captures at
  the trained timing, measuring each frame after the fact and warning
  when its median leaves the tolerance band. get_flat_training lists
  the stored records, each trained or stale against the live camera,
  or unknown, naming the failed read, while rp cannot read the camera.
  train_flats and take_flats put the cover back
  the way they found it and turn the panel off on every exit — success,
  error and cancellation alike — and a reopen that rp refuses for
  safety is a warning, not a failure. Every capture the provider makes,
  a search probe or a flat, names "panel" as its light_source, so rp
  takes it while conditions are unsafe: flats are what an unsafe hour
  is for.

  Flats are taken as the lights were. train_flats and take_flats each
  require a binning, a readout_mode, a gain and an offset, the last
  three null only for a camera without that property, and every capture
  the run makes names them. A setting null for a property the camera
  has, named for one it lacks, or a readout mode the camera does not
  list is refused before anything moves; a call that leaves one out is
  a JSON-RPC error. A record is kept per train, filter, binning and
  settings, so a filter holds records at several settings at once, and
  take_flats refuses, before it touches anything, a filter with no
  record at the settings its call names. The binning and settings a
  capture before them left on the camera are neither recorded nor
  compared.

  The simulator's camera lists one readout mode, "Default", and has
  neither a Gain nor an Offset, so a call names readout_mode "Default"
  and gain and offset null.

  These scenarios start all three processes (OmniSim, calibrator-flats,
  rp with the provider registered) and call the tools through rp's
  proxy, exactly as a session-runner document would.

  Scenario: The flats tools appear in rp's catalog ungated
    Given a running Alpaca simulator
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client lists available tools
    Then the tool list should include "train_flats"
    And the tool list should include "take_flats"
    And the tool list should include "get_flat_training"
    And the tool list should include "delete_flat_training"
    And the safety status should not list "train_flats" as gated
    And the safety status should not list "take_flats" as gated
    And the safety status should not list "get_flat_training" as gated
    And the safety status should not list "delete_flat_training" as gated

  # Tolerance 1.0 accepts any measured median: the first exposure
  # converges, and the contract under test is the record — its shape,
  # the camera facts it pins, and that get_flat_training reads it back
  # as trained against the live camera.
  Scenario: train_flats records a converged filter
    Given a running Alpaca simulator
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/trained" should have 1 entries
    And the tool result "/trained/0/filter" should be "Luminance"
    And the tool result "/trained/0/camera_id" should be "main-cam"
    And the tool result "/trained/0/train_id" should be "main"
    And the tool result "/unconverged" should have 0 entries
    And the calibrator panel should be off
    When the MCP client calls "get_flat_training" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/records" should have 1 entries
    And the tool result "/records/0/status" should be "trained"
    And the tool result "/records/0/record/filter" should be "Luminance"

  # Tolerance 0.0 converges only on an exact hit and one iteration per
  # brightness level gives the ladder nothing to work with: the filter
  # ends unconverged, is reported as such — a normal result, not a tool
  # error — and no record exists for it afterwards.
  Scenario: An unconverged filter is reported and writes no record
    Given a running Alpaca simulator
    And the flats provider is configured with tolerance "0.0"
    And the flats provider is configured with max_iterations "1"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Red"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/trained" should have 0 entries
    And the tool result "/unconverged" should have 1 entries
    And the tool result "/unconverged/0/filter" should be "Red"
    When the MCP client calls "get_flat_training" with {"train_id": "main", "filter": "Red"}
    Then the tool call should succeed
    And the tool result "/records" should have 0 entries

  Scenario: take_flats refuses an untrained filter before actuating
    Given a running Alpaca simulator
    And the cover starts closed
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "take_flats" with {"train_id": "main", "count": 2, "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should return an error
    And the error message should contain "Luminance untrained"
    And the error message should contain "run train_flats first"
    And the calibrator panel should be off
    And the cover should be closed

  Scenario: take_flats refuses a stale record naming the changed field
    Given a running Alpaca simulator
    And a stored flat training record for train "main" filter "Luminance" trained on camera "retired-cam"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "take_flats" with {"train_id": "main", "count": 1, "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should return an error
    And the error message should contain "Luminance stale"
    And the error message should contain "camera_id changed from retired-cam to main-cam"
    And the calibrator panel should be off
    When the MCP client calls "get_flat_training" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/records/0/status" should be "stale"

  # disconnect_device holds the camera out of rp, so get_camera_info
  # answers "camera not connected", as it does all day for a camera a
  # power map keeps off. The record is stored data: it is still listed,
  # its verdict unknown rather than trained, and the call does not fail.
  Scenario: get_flat_training lists the stored records as unknown while the camera is disconnected
    Given a running Alpaca simulator
    And a stored flat training record for train "main" filter "Luminance" trained on camera "main-cam"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "disconnect_device" with {"device_id": "main-cam"}
    Then the tool call should succeed
    When the MCP client calls "get_flat_training" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/camera" should be null
    And the tool result "/camera_error" should be "get_camera_info: camera not connected: main-cam"
    And the tool result "/records" should have 1 entries
    And the tool result "/records/0/record/filter" should be "Luminance"
    And the tool result "/records/0/status" should be "unknown"
    And the tool result "/records/0/stale" should have 0 entries
    And the tool result "/records/0/reason" should be "get_camera_info: camera not connected: main-cam"

  # A warning band of 0.0 marks every frame whose median is not exactly
  # the 50 % target, so the verification path is exercised on a
  # simulator whose flats never hit it to the ADU. The frames are still
  # captured and counted: verification is advisory.
  Scenario: take_flats captures the requested frames and warns on an out-of-range median
    Given a running Alpaca simulator
    And the flats provider is configured with tolerance "1.0"
    And the flats provider is configured with flat_warn_tolerance "0.0"
    And a test webhook receiver subscribed to "exposure_complete"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    When the MCP client calls "take_flats" with {"train_id": "main", "count": 2, "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/total_frames" should be 2
    And the tool result "/filters/0/filter" should be "Luminance"
    And the tool result "/filters/0/frames" should be 2
    And the tool result "/filters/0/out_of_range" should have 2 entries
    And the tool result "/warnings" should have 2 entries
    And the test webhook receiver should have received at least 2 "exposure_complete" events
    And the calibrator panel should be off

  # A 2x2 capture leaves the camera binned, and get_camera_info reports
  # what the last capture left. The probes name the binning and settings
  # of their call, so the record says 1x1, and a camera binned again
  # afterwards does not make it stale.
  Scenario: train_flats keys and stamps a record with the binning and settings it names, not those the camera was left at
    Given a running Alpaca simulator
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "capture" with {"camera_id": "main-cam", "duration": "100ms", "binning": "2x2", "frame_type": "Dark"}
    Then the tool call should succeed
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/trained/0/bin_x" should be 1
    And the tool result "/trained/0/bin_y" should be 1
    And the tool result "/trained/0/readout_mode" should be "Default"
    And the tool result "/trained/0/gain" should be null
    And the tool result "/trained/0/offset" should be null
    When the MCP client calls "capture" with {"camera_id": "main-cam", "duration": "100ms", "binning": "2x2", "frame_type": "Dark"}
    Then the tool call should succeed
    When the MCP client calls "get_flat_training" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/records/0/status" should be "trained"

  # rp writes the binning before every capture, so the camera reads the
  # binning of the last frame taken through it: 2x2 once flats are taken
  # at 2x2, after a 1x1 capture in between.
  Scenario: take_flats takes its flats at the binning and settings it names, whatever the camera was left at
    Given a running Alpaca simulator
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "2x2", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/trained/0/bin_x" should be 2
    And the tool result "/trained/0/bin_y" should be 2
    When the MCP client calls "capture" with {"camera_id": "main-cam", "duration": "100ms", "frame_type": "Dark"}
    Then the tool call should succeed
    When the MCP client calls "take_flats" with {"train_id": "main", "count": 1, "filters": ["Luminance"], "binning": "2x2", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/total_frames" should be 1
    And the tool result "/binning" should be "2x2"
    And the tool result "/readout_mode" should be "Default"
    And the tool result "/gain" should be null
    And the tool result "/offset" should be null
    And the tool result "/filters/0/binning" should be "2x2"
    When the MCP client calls "get_camera_info" with {"camera_id": "main-cam"}
    Then the tool call should succeed
    And the tool result "/bin_x" should be 2
    And the tool result "/bin_y" should be 2

  # Flats must match their lights' binning and settings: a call is
  # refused for a filter trained only at others, and takes the flats of
  # a filter trained at its own.
  Scenario: take_flats refuses a filter trained only at other settings than the ones it names
    Given a running Alpaca simulator
    And the cover starts closed
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    When the MCP client calls "take_flats" with {"train_id": "main", "count": 1, "filters": ["Luminance"], "binning": "2x2", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should return an error
    And the error message should contain "train 'main' is not ready for take_flats at 2x2, readout mode Default: Luminance untrained"
    And the error message should contain "run train_flats first"
    And the calibrator panel should be off
    And the cover should be closed
    When the MCP client calls "take_flats" with {"train_id": "main", "count": 1, "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/total_frames" should be 1
    And the tool result "/filters/0/binning" should be "1x1"

  # Training at 2x2 replaces only the 2x2 record: the 1x1 one stays, and
  # both read as trained against the live camera.
  Scenario: One filter holds its records at two settings at once
    Given a running Alpaca simulator
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "2x2", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    When the MCP client calls "get_flat_training" with {"train_id": "main", "filter": "Luminance"}
    Then the tool call should succeed
    And the tool result "/records" should have 2 entries
    And the tool result "/records/0/record/bin_x" should be 1
    And the tool result "/records/0/status" should be "trained"
    And the tool result "/records/1/record/bin_x" should be 2
    And the tool result "/records/1/status" should be "trained"
    When the MCP client calls "take_flats" with {"train_id": "main", "count": 1, "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/filters/0/binning" should be "1x1"
    When the MCP client calls "take_flats" with {"train_id": "main", "count": 1, "filters": ["Luminance"], "binning": "2x2", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/filters/0/binning" should be "2x2"

  # The cover starts open, so a run that got as far as closing it would
  # leave it closed: an open cover and a dark panel are a run that moved
  # nothing.
  Scenario Outline: A setting the camera does not have is refused before anything moves
    Given a running Alpaca simulator
    And the cover starts open
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "<tool>" with <arguments>
    Then the tool call should return an error
    And the error message should contain "<refusal>"
    And the calibrator panel should be off
    And the cover should be open

    Examples:
      | tool        | arguments                                                                                                                          | refusal                                                                                       |
      | train_flats | {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": null, "gain": null, "offset": null}                | camera 'main-cam' has readout modes (Default); name the readout mode its flats are taken at  |
      | take_flats  | {"train_id": "main", "count": 1, "filters": ["Luminance"], "binning": "1x1", "readout_mode": "High Gain", "gain": null, "offset": null} | readout mode 'High Gain' is not one of camera 'main-cam''s readout modes (Default)          |
      | train_flats | {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": 30, "offset": null}            | camera 'main-cam' has no Gain; pass gain null                                                 |
      | take_flats  | {"train_id": "main", "count": 1, "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": 10} | camera 'main-cam' has no Offset; pass offset null                                            |

  # A setting is required even where the camera lacks the property: null
  # says so, and leaving it out is a malformed call, which rp relays as
  # the provider's JSON-RPC error.
  Scenario: A call that leaves out a setting is refused as a malformed call before anything moves
    Given a running Alpaca simulator
    And the cover starts open
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "offset": null}
    Then the tool call should return an error
    And the error message should contain "missing field `gain`"
    And the calibrator panel should be off
    And the cover should be open

  # The simulator's camera bins at most 4. rp refuses the first probe
  # before anything is exposed, and the cleanup puts the rig back.
  Scenario: A training binning the camera cannot do fails with rp's refusal, its panel off
    Given a running Alpaca simulator
    And the cover starts closed
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "5x5", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should return an error
    And the error message should contain "invalid binning 5x5"
    And the error message should contain "bins at most 4 on x"
    And the calibrator panel should be off
    And the cover should be closed

  Scenario: A filterless train trains and takes flats under the train id alone
    Given a running Alpaca simulator
    And the flats provider is configured with tolerance "1.0"
    And rp is running with a filterless imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/trained" should have 1 entries
    And the tool result "/trained/0/filter" should be null
    When the MCP client calls "take_flats" with {"train_id": "main", "count": 1, "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/total_frames" should be 1
    And the tool result "/filters/0/filter" should be null

  Scenario: Passing filters for a filterless train is an error naming the train
    Given a running Alpaca simulator
    And rp is running with a filterless imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should return an error
    And the error message should contain "train 'main' has no filter wheel"

  Scenario: A filter the wheel does not have is an error listing the wheel's filters
    Given a running Alpaca simulator
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Ha"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should return an error
    And the error message should contain "filter 'Ha' is not on train 'main'"
    And the error message should contain "Luminance, Red, Green, Blue"

  # The caller going away is the cancellation: rp cancels the proxied
  # call and forwards notifications/cancelled to the provider, whose
  # cleanup then runs on a token the cancellation cannot reach. Fifty
  # simulator flats take well over a minute, so a panel that is off
  # within 20 s of the disconnect is a run that stopped early.
  Scenario: A cancelled take_flats turns the panel off and restores an open cover
    Given a running Alpaca simulator
    And the cover starts open
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the cover should be open
    When a second MCP client starts "take_flats" with {"train_id": "main", "count": 50, "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null} in the background
    And the calibrator panel is lit
    And the second MCP client disconnects
    Then the calibrator panel should be off within 20 seconds
    And the cover should be open within 30 seconds

  # Conditions turn unsafe before the call. rp's unsafe transition closes
  # the cover, which is then opened on the simulator, as a close that
  # failed leaves it, so the run starts with a cover to restore. The
  # ungated flats tools still run behind a closed cover, and only the
  # reopen — open_cover, which rp gates — is refused. The flats succeed,
  # the refusal is a warning, and the cover correctly stays closed.
  Scenario: A refused open_cover after an unsafe transition is a warning, not a failure
    Given a running Alpaca simulator
    And a safety monitor on the simulator
    And the cover starts open
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the safety monitor reports unsafe
    And the safety status reports overall "unsafe" within 5 seconds
    Then the cover should be closed within 30 seconds
    When the cover is opened on the simulator
    And the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/trained" should have 1 entries
    And the tool result "/cover_restored" should be false
    And the tool result "/warnings" should contain an entry mentioning "open_cover"
    And the calibrator panel should be off
    And the cover should be closed

  # rp refuses a capture that needs the sky while unsafe and takes one
  # that names the panel as its light source (rp.md § Capture Tool
  # Details, *Light source*). The search's probes and the flats both
  # name it, so training and taking flats both work behind the closed
  # cover.
  Scenario: Flats are trained and taken while conditions are unsafe
    Given a running Alpaca simulator
    And a safety monitor on the simulator
    And the flats provider is configured with tolerance "1.0"
    And rp is running with an imaging train on the simulator and calibrator-flats registered as a tool provider
    And an MCP client connected to rp
    When the safety monitor reports unsafe
    And the safety status reports overall "unsafe" within 5 seconds
    And the MCP client calls "train_flats" with {"train_id": "main", "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/trained" should have 1 entries
    When the MCP client calls "take_flats" with {"train_id": "main", "count": 1, "filters": ["Luminance"], "binning": "1x1", "readout_mode": "Default", "gain": null, "offset": null}
    Then the tool call should succeed
    And the tool result "/total_frames" should be 1
    And the calibrator panel should be off
    And the cover should be closed
