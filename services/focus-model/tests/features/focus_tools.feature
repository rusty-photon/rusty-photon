@serial
Feature: Focus tools served through rp
  focus-model is a tool provider: rp dials it at startup, merges
  focus_train, determine_filter_offsets, calibrate_temperature,
  get_sweep_plan, get_focus_model, get_focus_runs, set_focus_offsets
  and reset_focus_model into its catalog, and proxies calls to it. Every tool takes a train_id and resolves the train's
  terminal focuser, camera, filter wheel and optical facts through rp's
  own get_train_info; the provider then drives the sweep by calling
  rp's primitive tools as an MCP client. The sweep is sized from the
  critical focus zone of the optics at the filter's wavelength and the
  HFR growth the train's central obstruction sets, its
  start is predicted from the remembered focus plus the filter offset
  and temperature terms the record can supply, its samples are fitted
  with the hyperbolic defocus curve, a train's min_fit_r_squared (unset
  by default) failing a fit below it as poor_fit, and every run — the
  ones that fail included — is recorded with its curve points, its
  prediction and its outcome. Each attempt takes a reference frame at
  its centre and measures the stars it lists, and only those, at every
  frame of its walk; a sample with fewer than two of them measured is
  sparse, one with none starless. A record measured through another
  camera, focuser, filter set, optics or temperature sensor is stale
  and predicts nothing; an optical fact either side does not know is
  no change. A train's temperature_sensor names another focuser whose
  probe stands in where the train's own focuser has none, and every
  sweep, and every write that would take it into a record, refuses it
  while the train's own focuser reports a temperature. A sweep that fails after every attempt
  puts the focuser back where the call found it. Every focus_train
  walks rp's refocus plan for the train, one sweep per step, each of
  its focuser through its run train's camera. Because
  focus_train is declared a focus tool in the registration, rp brackets
  each call with the focus event triple. The registration leaves
  focus_train and determine_filter_offsets gated, since on a guiding
  train they re-centre the target, and the other six ungated.

  Every sweep in these scenarios ends in not_enough_stars: the train's
  block pins a detection threshold no simulator frame can clear, so
  the frames read as starless whatever the runner's clock does to the
  exposure (testing.md §5.13). The scenarios assert the deterministic
  artifacts — the derived sweep, the prediction, the grid walk, the
  retry, the put-back, the record, the events and the guider
  handshake — and leave the fitted outcome to the unit tests over
  recorded curves.

  These scenarios start all three processes (OmniSim, focus-model, rp
  with the provider registered) and call the tools through rp's proxy,
  exactly as a session-runner document would.

  Scenario: The focus tools appear in rp's catalog, the two that sweep gated
    Given a running Alpaca simulator
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client lists available tools
    Then the tool list should include "focus_train"
    And the tool list should include "determine_filter_offsets"
    And the tool list should include "calibrate_temperature"
    And the tool list should include "get_sweep_plan"
    And the tool list should include "get_focus_model"
    And the tool list should include "get_focus_runs"
    And the tool list should include "set_focus_offsets"
    And the tool list should include "reset_focus_model"
    And the safety status should list "focus_train" as gated
    And the safety status should list "determine_filter_offsets" as gated
    And the safety status should not list "calibrate_temperature" as gated
    And the safety status should not list "get_sweep_plan" as gated
    And the safety status should not list "get_focus_model" as gated
    And the safety status should not list "get_focus_runs" as gated
    And the safety status should not list "set_focus_offsets" as gated
    And the safety status should not list "reset_focus_model" as gated

  # The reference rig: an unobstructed 500 mm at f/5, a 5.6 µm camera
  # and a 2.5 µm/step focuser at 550 nm. CFZ = 4.88 × 0.55 × 25 =
  # 67.1 µm = 26.84 steps; the blur constant of an unobstructed aperture
  # is 0.5 × √(1/2) = 0.3536, so the geometry predicts 3.157 px per 100
  # steps; 2.5" seeing at 2.31"/px is a 0.54 px focused HFR, so the
  # sweep reaches 4× that at a half width of 67. Nine samples across it
  # would step by 16.75, so the step is 17 and the 134-step spread holds
  # eight of them.
  Scenario: get_sweep_plan derives the sweep from the train's optics
    Given a running Alpaca simulator
    And the focuser is configured with microns_per_step 2.5
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_sweep_plan" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/source" should be the JSON "derived"
    And the tool result at "/half_width" should be the JSON 67
    And the tool result at "/step_size" should be the JSON 17
    And the tool result at "/points" should be the JSON 8
    And the tool result at "/wavelength_nm" should be the JSON 550.0
    And the tool result at "/predicted_slope" should be the JSON 3.1567267017
    And the tool result at "/optics/obstruction_ratio" should be the JSON 0.0
    And the tool result at "/measured_slope" should be the JSON null
    And the tool result at "/configured" should be the JSON null

  # The same rig with a 50 mm obstruction on its 100 mm aperture: ε = 0.5
  # puts the blur constant at 0.5 × √(1.25/2) = 0.3953, so a defocused
  # star grows faster, 3.529 px per 100 steps, and the sweep reaches 4×
  # the focused HFR at a half width of 60, nine samples stepping by 15.
  Scenario: An obstructed train's steeper wing sizes a narrower sweep
    Given a running Alpaca simulator
    And the focuser is configured with microns_per_step 2.5
    And the train is configured with an obstruction of 50.0 mm
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_sweep_plan" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/optics/obstruction_mm" should be the JSON 50.0
    And the tool result at "/optics/obstruction_ratio" should be the JSON 0.5
    And the tool result at "/predicted_slope" should be the JSON 3.5293277457
    And the tool result at "/half_width" should be the JSON 60
    And the tool result at "/step_size" should be the JSON 15
    And the tool result at "/points" should be the JSON 9

  # The reference train stopped down to 40 mm is f/12.5. At 560 nm
  # behind a 0.5 µm/step focuser its CFZ is 4.88 × 0.56 × 12.5² =
  # 427 µm, exactly 854 steps, so half of it floors the step at 427:
  # the step counts are worked to a millionth of a step, and the
  # floating-point 854.0000000000001 is not one step more. The
  # geometry wants a half width of 830 and an even step of 208, which
  # the floor overrides; the 1660-step spread holds four steps of 427.
  Scenario: A critical focus zone of whole steps floors the step at exactly half of it
    Given a running Alpaca simulator
    And the focuser is configured with microns_per_step 0.5
    And the train is configured with an aperture of 40.0 mm
    And the filter wheel's "Luminance" filter is configured at 560 nm
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_sweep_plan" with {"train_id": "main", "filter": "Luminance"}
    Then the tool call should succeed
    And the tool result at "/optics/focal_ratio" should be the JSON 12.5
    And the tool result at "/cfz_steps" should be the JSON 854.0
    And the tool result at "/half_width" should be the JSON 830
    And the tool result at "/step_size" should be the JSON 427
    And the tool result at "/points" should be the JSON 4

  # No microns_per_step in the config: the focuser's ASCOM StepSize,
  # 20 µm on the simulator, is the fact instead. The coarser step
  # shrinks the half width to 9 and the CFZ floor of 3.355/2 lifts the
  # step off the even spread of 3.
  Scenario: The sweep falls back to the focuser's reported step size
    Given a running Alpaca simulator
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_sweep_plan" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/half_width" should be the JSON 9
    And the tool result at "/step_size" should be the JSON 3
    And the tool result at "/points" should be the JSON 7
    And the tool result at "/optics/microns_per_step" should be the JSON 20.0

  Scenario: A narrowband filter is sized at its own wavelength
    Given a running Alpaca simulator
    And the focuser is configured with microns_per_step 2.5
    And the filter wheel's "Ha" filter is configured at 656 nm
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_sweep_plan" with {"train_id": "main", "filter": "Ha"}
    Then the tool call should succeed
    And the tool result at "/wavelength_nm" should be the JSON 656.0

  Scenario: A configured sweep overrides the derivation and reports its source
    Given a running Alpaca simulator
    And the focus provider is configured for train "main" with step_size "40"
    And the focus provider is configured for train "main" with half_width "200"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_sweep_plan" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/source" should be the JSON "configured"
    And the tool result at "/step_size" should be the JSON 40
    And the tool result at "/half_width" should be the JSON 200
    And the tool result at "/configured/step_size" should be the JSON 40

  Scenario: One override leaves the other derived
    Given a running Alpaca simulator
    And the focuser is configured with microns_per_step 2.5
    And the focus provider is configured for train "main" with half_width "200"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_sweep_plan" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/source" should be the JSON "mixed"
    And the tool result at "/half_width" should be the JSON 200
    And the tool result at "/step_size" should be the JSON 50

  Scenario: A train without an aperture and without a configured sweep names the missing fact
    Given a running Alpaca simulator
    And rp is running with a focus train without an aperture and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_sweep_plan" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "aperture_mm is unknown"
    And the error message should contain "trains.main.step_size"

  # With no filter argument the preview reads the wheel for the filter in
  # the path, as focus_train would. A wheel rp cannot reach, as a
  # powered-off one is, leaves that filter unknown, and a plan for any
  # other filter would not say so. A named filter needs no wheel read.
  Scenario: A preview of the filter in the path is refused when the wheel cannot be read
    Given a running Alpaca simulator
    And rp is running with a focus train whose filter wheel rp cannot reach and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_sweep_plan" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "train 'main' cannot preview the filter in the path: wheel 'main-fw' could not be read"
    And the error message should contain "filter wheel not connected: main-fw"
    And the error message should contain "pass filter to preview a named filter without reading the wheel"

  Scenario: A named filter is planned without reading the wheel
    Given a running Alpaca simulator
    And rp is running with a focus train whose filter wheel rp cannot reach and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_sweep_plan" with {"train_id": "main", "filter": "Ha"}
    Then the tool call should succeed
    And the tool result at "/filter" should be the JSON "Ha"

  Scenario: A filter the wheel does not have is refused naming the wheel's filters
    Given a running Alpaca simulator
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "focus_train" with {"train_id": "main", "filter": "OIII"}
    Then the tool call should return an error
    And the error message should contain "filter 'OIII' is not on train 'main'"
    And the error message should contain "Luminance, Ha"

  Scenario: An unknown train is rp's own error, relayed
    Given a running Alpaca simulator
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "focus_train" with {"train_id": "nope"}
    Then the tool call should return an error
    And the error message should contain "train not found: nope"

  # A starless sweep walks the grid, fails to fit, and — with one
  # attempt configured — puts the focuser back where the call found it
  # before erroring. The error carries the attempt count, the
  # prediction and the samples, so the run is diagnosable without
  # re-measuring a frame.
  Scenario: A starless sweep restores the starting position and reports its curve
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "not enough stars"
    And the error message should contain "attempts: 1"
    And the error message should contain "curve_points"
    And the focuser should be back at position 25000 within 60 seconds

  Scenario: A failed sweep is repeated before it errors
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And the focus provider is configured for train "main" with max_attempts "2"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "attempts: 2"

  # A starless sweep says nothing about which side focus lies on, so the
  # retry walks the same grid. The attempts log names, for each attempt
  # that failed to fit, why, where its grid was centred, how many stars
  # its reference frame listed, what the gate left of it and what the
  # sweep did next, and each entry's points count splits the run's curve
  # points by attempt. A reference frame that lists no star leaves its
  # attempt nothing to measure: the walk still records each frame,
  # every point starless.
  Scenario: A repeated sweep records why each attempt failed and what came next
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And the focus provider is configured for train "main" with max_attempts "2"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "attempts_log"
    When the MCP client calls "get_focus_runs" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/runs/0/curve_points" should have 14 entries
    And the tool result "/runs/0/attempts_log" should have 2 entries
    And the tool result at "/runs/0/attempts_log/0/attempt" should be the JSON 1
    And the tool result at "/runs/0/attempts_log/0/outcome" should be the JSON "not_enough_stars"
    And the tool result at "/runs/0/attempts_log/0/centre" should be the JSON 25000
    And the tool result at "/runs/0/attempts_log/0/listed" should be the JSON 0
    And the tool result at "/runs/0/attempts_log/0/points" should be the JSON 7
    And the tool result at "/runs/0/attempts_log/0/accepted" should be the JSON 0
    And the tool result at "/runs/0/attempts_log/0/sparse" should be the JSON 0
    And the tool result at "/runs/0/attempts_log/0/starless" should be the JSON 7
    And the tool result at "/runs/0/attempts_log/0/retry" should be the JSON "same_grid"
    And the tool result at "/runs/0/attempts_log/0/next_centre" should be the JSON 25000
    And the tool result at "/runs/0/attempts_log/1/attempt" should be the JSON 2
    And the tool result at "/runs/0/attempts_log/1/retry" should be the JSON "no_attempts_left"
    And the tool result at "/runs/0/attempts_log/1/next_centre" should be the JSON null
    And the tool result at "/runs/0/reference/position" should be the JSON 25000
    And the tool result at "/runs/0/reference/listed" should be the JSON 0

  # rp brackets a focus tool named in the registration's focus_tools
  # map with the same event triple it emits around its own sweeps, so a
  # night watching the stream sees one focus vocabulary whoever ran the
  # sweep.
  Scenario: rp brackets the call with the focus events
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a test webhook receiver subscribed to "focus_started"
    And a test webhook receiver subscribed to "focus_failed"
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    And the test webhook receiver should have received at least 1 "focus_started" event
    And the test webhook receiver should have received at least 1 "focus_failed" event

  # Every run is recorded, the failed ones most of all: the morning
  # after, the operator reads the outcome, the samples the sweep
  # measured and the prediction it made.
  Scenario: A failed run is recorded with its curve points and its outcome
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    When the MCP client calls "get_focus_runs" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/total" should be the JSON 1
    And the tool result at "/runs/0/outcome" should be the JSON "not_enough_stars"
    And the tool result at "/runs/0/position" should be the JSON null
    And the tool result "/runs/0/curve_points" should have 7 entries
    And the tool result at "/runs/0/prediction/start" should be the JSON null
    And the tool result at "/runs/0/method" should be the JSON "sweep"
    And the tool result at "/runs/0/short" should be the JSON null
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/model" should be the JSON "fresh"
    And the tool result at "/runs_recorded" should be the JSON 1
    And the tool result "/last_good" should have 0 entries

  # A fit-quality floor judges a fit. A starless sweep has none, so it
  # still fails on its stars, and the run records no R².
  Scenario: A configured fit threshold leaves a starless sweep failing on its stars
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And the focus provider is configured for train "main" with max_attempts "1"
    And the focus provider is configured for train "main" with min_fit_r_squared "0.9"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "not enough stars"
    When the MCP client calls "get_focus_runs" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/runs/0/outcome" should be the JSON "not_enough_stars"
    And the tool result at "/runs/0/fit_r_squared" should be the JSON null

  # A seeded last good focus is the anchor: the provider moves there
  # before the sweep and says so in the run it records.
  Scenario: A remembered focus predicts the start of the next sweep
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stored focus model for train "main" with a last good position of 25200
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    When the MCP client calls "get_focus_runs" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/runs/0/prediction/start" should be the JSON 25200
    And the tool result at "/runs/0/prediction/moved" should be the JSON true
    And the tool result at "/runs/0/prediction/missing/0" should be the JSON "temperature_coefficient"

  # A predicted start is measured before it is trusted: the short focus
  # takes the attempt's reference frame there, then a frame either side,
  # and holds only when the three place focus near the start and a frame
  # there confirms it. The simulator's frames hold no stars, so the
  # reference frame lists none and the short focus gives way to the grid
  # before it takes a wing frame, as sparse. The grid is walked from the
  # same reference frame, centred where the short focus was, and the run
  # records both: the record's last good HFR of 1.5 px sizes that grid
  # to nine points.
  Scenario: A short focus tried at the predicted start gives way to the grid on a starless sky
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stored focus model for train "main" with a last good position of 25200
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "not enough stars"
    When the MCP client calls "get_focus_runs" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/runs/0/method" should be the JSON "sweep"
    And the tool result at "/runs/0/short/centre" should be the JSON 25200
    And the tool result at "/runs/0/short/fallback" should be the JSON "sparse"
    And the tool result "/runs/0/short/points" should have 1 entries
    And the tool result at "/runs/0/short/points/0/position" should be the JSON 25200
    And the tool result at "/runs/0/short/points/0/star_count" should be the JSON 0
    And the tool result at "/runs/0/short/vertex" should be the JSON null
    And the tool result at "/runs/0/short/grid_centre" should be the JSON null
    And the tool result "/runs/0/curve_points" should have 9 entries
    And the tool result at "/runs/0/reference/position" should be the JSON 25200

  # Half the reference rig's 26.84-step critical focus zone is 13.42
  # steps, so a remembered focus 13 steps from where the focuser stands
  # is the same focus: the provider leaves the focuser where it is and
  # says why in the run it records. The half zone is rounded up to the
  # 14 a move of whole steps is compared against.
  Scenario: A prediction closer than half a critical focus zone is not moved to
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And the focuser is configured with microns_per_step 2.5
    And a stored focus model for train "main" with a last good position of 25013
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    When the MCP client calls "get_focus_runs" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/runs/0/prediction/from_position" should be the JSON 25000
    And the tool result at "/runs/0/prediction/start" should be the JSON 25013
    And the tool result at "/runs/0/prediction/moved" should be the JSON false
    And the tool result at "/runs/0/prediction/skipped" should be the JSON "within 14 steps of the current position"

  # The identity fields catch a camera swap: the record predicts
  # nothing, says which field moved on, and the next run replaces it.
  Scenario: A record trained on another camera is stale and the next run resets it
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stored focus model for train "main" trained on camera "retired-cam"
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/model" should be the JSON "stale: camera_id changed from retired-cam to main-cam"
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    When the MCP client calls "get_focus_runs" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/total" should be the JSON 1
    And the tool result at "/runs/0/prediction/start" should be the JSON null
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/model" should be the JSON "fresh"
    And the tool result at "/camera_id" should be the JSON "main-cam"

  # The optics are identity too: a record measured at another aperture
  # is stale like one measured through another camera, and the next run
  # replaces it with a record that holds the train's optics.
  Scenario: A record trained at another aperture is stale and the next run resets it
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stored focus model for train "main" trained at an aperture of 90.0 mm
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/model" should be the JSON "stale: aperture_mm changed from 90 to 100"
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/model" should be the JSON "fresh"
    And the tool result at "/runs_recorded" should be the JSON 1
    And the tool result at "/optics/aperture_mm" should be the JSON 100.0

  # A record that holds no optics, as one written before the store kept
  # them does, is compared on nothing: it stays fresh and still predicts,
  # and its next run fills the optics in rather than resetting it.
  Scenario: A record that holds no optics stays fresh and takes the train's on its next run
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stored focus model for train "main" with a last good position of 25200
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/model" should be the JSON "fresh"
    And the tool result at "/optics" should be the JSON null
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/model" should be the JSON "fresh"
    And the tool result "/last_good" should have 1 entries
    And the tool result at "/optics/focal_length_mm" should be the JSON 500.0
    And the tool result at "/optics/aperture_mm" should be the JSON 100.0
    And the tool result at "/optics/obstruction_mm" should be the JSON null
    And the tool result at "/optics/pixel_size_um" should be the JSON 5.6
    And the tool result at "/optics/filter_wavelengths_nm" should be the JSON {"Luminance": null, "Ha": null}

  # The simulator's focuser has a probe, so a stand-in named for its
  # train is refused by every sweep before anything moves: a session
  # refocuses on that focuser's readings, and a stand-in would put its
  # baseline on another sensor. The refusal comes before the sweep is
  # planned, so nothing is recorded. The stand-in's own reading, on a
  # focuser without a probe, is the unit tests'.
  Scenario: A stand-in temperature sensor is refused while the train's own focuser reports a temperature
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And the focus provider is configured for train "main" with temperature_sensor "oag-focuser"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "train 'main' names temperature_sensor 'oag-focuser', but its own focuser 'main-focuser' reports a temperature"
    And the error message should contain "remove trains.main.temperature_sensor"
    When the MCP client calls "determine_filter_offsets" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "train 'main' names temperature_sensor 'oag-focuser', but its own focuser 'main-focuser' reports a temperature"
    When the MCP client calls "get_focus_runs" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/total" should be the JSON 0
    And the focuser should be back at position 25000 within 5 seconds

  # The sensor is part of the record's identity. Naming one makes a
  # record measured through the train's own focuser stale, like a
  # camera swap. A reset takes a new sensor on only after the checks a
  # sweep makes: on the simulator's train, whose focuser has a probe,
  # it refuses, and the record is left as it was. The reset that takes
  # a sensor on is the unit tests'.
  Scenario: Naming a stand-in temperature sensor makes the record stale, and a reset refuses one a sweep would refuse
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stored focus model for train "main" with a last good position of 25200
    And the focus provider is configured for train "main" with temperature_sensor "oag-focuser"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/model" should be the JSON "stale: temperature_sensor changed from none to oag-focuser"
    And the tool result at "/temperature_sensor" should be the JSON null
    When the MCP client calls "reset_focus_model" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "train 'main' names temperature_sensor 'oag-focuser', but its own focuser 'main-focuser' reports a temperature"
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/model" should be the JSON "stale: temperature_sensor changed from none to oag-focuser"
    And the tool result "/last_good" should have 1 entries

  Scenario: Offsets are entered by hand and validated against the wheel
    Given a running Alpaca simulator
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "set_focus_offsets" with {"train_id": "main", "reference": "Luminance", "offsets": {"Ha": 46}}
    Then the tool call should succeed
    And the tool result at "/reference_filter" should be the JSON "Luminance"
    And the tool result at "/offsets/Ha" should be the JSON 46
    And the tool result at "/offsets/Luminance" should be the JSON 0
    When the MCP client calls "set_focus_offsets" with {"train_id": "main", "reference": "Luminance", "offsets": {"OIII": 12}}
    Then the tool call should return an error
    And the error message should contain "filter 'OIII' is not on train 'main'"
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/offsets/Ha" should be the JSON 46

  # An offset is a difference between two filters: the procedure needs a
  # wheel to turn, and needs something on it besides the reference. Both
  # refusals land before anything moves.
  Scenario: The offsets procedure refuses a train it cannot measure across
    Given a running Alpaca simulator
    And rp is running with a focus train without a filter wheel and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "determine_filter_offsets" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "train 'main' has no filter wheel"

  Scenario: The arguments are checked against the wheel before the first sweep
    Given a running Alpaca simulator
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "determine_filter_offsets" with {"train_id": "main", "filters": ["Ha"], "reference": "Luminance"}
    Then the tool call should return an error
    And the error message should contain "reference 'Luminance' is not in filters: Ha"
    When the MCP client calls "determine_filter_offsets" with {"train_id": "main", "filters": ["Luminance"]}
    Then the tool call should return an error
    And the error message should contain "train 'main' has no filter to measure against 'Luminance'"
    When the MCP client calls "determine_filter_offsets" with {"train_id": "main", "rounds": 6}
    Then the tool call should return an error
    And the error message should contain "rounds must be between 1 and 5"
    When the MCP client calls "determine_filter_offsets" with {"train_id": "main", "filters": ["Luminance", "OIII"]}
    Then the tool call should return an error
    And the error message should contain "filter 'OIII' is not on train 'main'"

  # One round across a two-filter wheel, measured against a simulator
  # with no stars in it: the reference, the other filter, and the
  # reference again to close the round. All three sweeps run and all
  # three are recorded — the history is the account of the attempt —
  # but an offset differences confirmed positions, and there are none,
  # so nothing is written and the error says how many sweeps came up
  # short. The wheel and the focuser go back to where the call found
  # them.
  Scenario: A procedure whose sweeps never confirm writes no offset and says so
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "determine_filter_offsets" with {"train_id": "main", "rounds": 1}
    Then the tool call should return an error
    And the error message should contain "no filter was measured against 'Luminance': 3 of 3 sweeps did not confirm"
    And the simulator's filter wheel should be at position 0
    And the focuser should be back at position 25000 within 60 seconds
    When the MCP client calls "get_focus_runs" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/total" should be the JSON 3
    And the tool result at "/runs/0/filter" should be the JSON "Luminance"
    And the tool result at "/runs/1/filter" should be the JSON "Ha"
    And the tool result at "/runs/2/filter" should be the JSON "Luminance"
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/reference_filter" should be the JSON null

  # An offset is the difference of two vertices measured minutes apart,
  # and a short focus leans a few steps toward where it started, so the
  # procedure's sweeps never try one, even where a remembered focus
  # predicts their start.
  Scenario: The offsets procedure never tries a short focus
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stored focus model for train "main" with a last good position of 25200
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "determine_filter_offsets" with {"train_id": "main", "rounds": 1}
    Then the tool call should return an error
    When the MCP client calls "get_focus_runs" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/runs/2/filter" should be the JSON "Luminance"
    And the tool result at "/runs/2/prediction/start" should be the JSON 25200
    And the tool result at "/runs/2/method" should be the JSON "sweep"
    And the tool result at "/runs/2/short" should be the JSON null
    And the tool result at "/runs/0/short" should be the JSON null

  # The coefficient is the slope of a line through what the train has
  # already measured. Five confirmed runs, 3 °C apart and 60 steps
  # lower each time, are −20 steps per °C with nothing left over. No
  # filter offset enters the fit: every run was taken through
  # Luminance, and a constant shifts the line without tilting it.
  Scenario: A season of confirmed runs fits the temperature coefficient
    Given a running Alpaca simulator
    And a stored focus model for train "main" with confirmed runs "5:24950, 8:24890, 11:24830, 14:24770, 17:24710"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "calibrate_temperature" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/coefficient_steps_per_c" should be the JSON -20.0
    And the tool result at "/runs" should be the JSON 5
    And the tool result at "/short_runs" should be the JSON 0
    And the tool result at "/span_c" should be the JSON 12.0
    And the tool result at "/residual_steps" should be the JSON 0.0
    And the tool result at "/short_offset_steps" should be the JSON null
    And the tool result at "/filters/0" should be the JSON "Luminance"
    And the tool result "/unused" should have 0 entries
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/temperature_coefficient" should be the JSON -20.0
    And the tool result at "/coefficient_runs" should be the JSON 5
    And the tool result at "/coefficient_span_c" should be the JSON 12.0
    And the tool result at "/coefficient_since" should be the JSON null

  # A short focus reads a constant few steps from the sweeps around it.
  # The three short runs, from colder nights than the five sweeps, sit
  # 2 steps below the sweeps' line: one line through all eight would
  # read that step as temperature and tilt. With an intercept of their
  # own the two kinds share the sweeps' −20 steps per °C with nothing
  # left over, and the slope stands on the sweeps' 12 °C, the wider of
  # the two kinds' spans.
  Scenario: Short runs fit the coefficient about an intercept of their own
    Given a running Alpaca simulator
    And a stored focus model for train "main" with confirmed sweeps "5:24950, 8:24890, 11:24830, 14:24770, 17:24710" and short runs "-4:25128, -1:25068, 2:25008"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "calibrate_temperature" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/coefficient_steps_per_c" should be the JSON -20.0
    And the tool result at "/runs" should be the JSON 8
    And the tool result at "/short_runs" should be the JSON 3
    And the tool result at "/short_offset_steps" should be the JSON -2.0
    And the tool result at "/span_c" should be the JSON 12.0
    And the tool result at "/residual_steps" should be the JSON 0.0
    And the tool result "/unused" should have 0 entries

  # A mechanical change to the train — a focuser re-seated, a spacer
  # added — moves focus at the same temperature, and a line through
  # runs from both sides of it reads that step as temperature. The
  # runs are seeded a day apart from 2026-09-01: the first three sit
  # 60 steps out from the five after them, and a cut-off at the fourth
  # night fits the five alone, −20 steps per °C with nothing left
  # over. The three stay in the record, counted in unused, and the
  # record keeps the cut-off beside the coefficient.
  Scenario: A cut-off fits only the runs recorded since a mechanical shift
    Given a running Alpaca simulator
    And a stored focus model for train "main" with confirmed runs "11:24890, 14:24830, 17:24770, 5:24950, 8:24890, 11:24830, 14:24770, 17:24710"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "calibrate_temperature" with {"train_id": "main", "since": "2026-09-04T00:00:00Z"}
    Then the tool call should succeed
    And the tool result at "/coefficient_steps_per_c" should be the JSON -20.0
    And the tool result at "/runs" should be the JSON 5
    And the tool result at "/residual_steps" should be the JSON 0.0
    And the tool result at "/since" should be the JSON "2026-09-04T00:00:00Z"
    And the tool result "/unused" should have 1 entries
    And the tool result at "/unused/0/why" should be the JSON "ran before 2026-09-04T00:00:00Z"
    And the tool result at "/unused/0/runs" should be the JSON 3
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/temperature_coefficient" should be the JSON -20.0
    And the tool result at "/coefficient_since" should be the JSON "2026-09-04T00:00:00Z"
    And the tool result at "/runs_recorded" should be the JSON 8

  # A cut-off is an instant: a date alone, or a time without its
  # offset, names a different one in every time zone, and the call
  # refuses it rather than guess.
  Scenario: A cut-off that names no instant is refused before the fit
    Given a running Alpaca simulator
    And a stored focus model for train "main" with confirmed runs "5:24950, 8:24890, 11:24830, 14:24770, 17:24710"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "calibrate_temperature" with {"train_id": "main", "since": "2026-09-04"}
    Then the tool call should return an error
    And the error message should contain "since '2026-09-04' is not an RFC 3339 timestamp such as 2026-11-30T00:00:00Z"
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/temperature_coefficient" should be the JSON null

  # A probe reports short decimals, which binary floating point carries
  # inexactly: 5.1 − 2.1 computes as 2.9999999999999996, and an EAF's
  # f32 readings of 5.03 and 8.03, widened, are 2.999999523162842
  # apart. The span is measured to a thousandth of a degree, so five
  # runs whose readings span exactly 3 °C meet the 3 °C threshold, and
  # the span reported and written is the 3 the readings show.
  Scenario Outline: Readings in <readings> that span exactly the threshold fit a coefficient
    Given a running Alpaca simulator
    And a stored focus model for train "main" with confirmed runs "<runs>"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "calibrate_temperature" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/runs" should be the JSON 5
    And the tool result at "/span_c" should be the JSON 3.0
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/coefficient_span_c" should be the JSON 3.0

    Examples:
      | readings              | runs                                                                                                                      |
      | tenths of a degree    | 2.1:25000, 2.9:24984, 3.6:24970, 4.4:24954, 5.1:24940                                                                     |
      | an EAF's widened f32s | 5.03000020980835:25000, 5.829999923706055:24984, 6.53000020980835:24970, 7.329999923706055:24954, 8.029999732971191:24940 |

  # A coefficient nothing supports is worse than none, because the
  # predicted start moves the focuser by it. Both thresholds are named
  # by the refusal, and neither refusal writes.
  Scenario: A history too short for a coefficient is refused by its threshold
    Given a running Alpaca simulator
    And a stored focus model for train "main" with confirmed runs "5:24950, 8:24890, 11:24830"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "calibrate_temperature" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "a coefficient needs 5 runs (min_calibration_runs) and train 'main' has 3"
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/temperature_coefficient" should be the JSON null

  Scenario: A history that never left one temperature is refused by its threshold
    Given a running Alpaca simulator
    And a stored focus model for train "main" with confirmed runs "10:24950, 10.5:24940, 11:24930, 11.5:24920, 12:24910"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "calibrate_temperature" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "a coefficient needs a temperature span of 3 °C (min_calibration_span_c) and the 5 runs of train 'main' span 2 °C"
    When the MCP client calls "get_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/temperature_coefficient" should be the JSON null

  # A re-homed focuser invalidates the measurements the identity
  # fields cannot see; the offsets are differences between filters and
  # survive it.
  Scenario: A reset drops the measurements and keeps the offsets
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stored focus model for train "main" with a last good position of 25200
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "set_focus_offsets" with {"train_id": "main", "reference": "Luminance", "offsets": {"Ha": 46}}
    Then the tool call should succeed
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    When the MCP client calls "reset_focus_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/dropped" should have 3 entries
    And the tool result at "/model/runs_recorded" should be the JSON 0
    And the tool result "/model/last_good" should have 0 entries
    And the tool result at "/model/offsets/Ha" should be the JSON 46

  Scenario: get_focus_runs answers the newest runs first and refuses a zero limit
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    When the MCP client calls "focus_train" with {"train_id": "main", "filter": "Ha"}
    Then the tool call should return an error
    When the MCP client calls "get_focus_runs" with {"train_id": "main", "limit": 1}
    Then the tool call should succeed
    And the tool result at "/total" should be the JSON 2
    And the tool result "/runs" should have 1 entries
    And the tool result at "/runs/0/filter" should be the JSON "Ha"
    When the MCP client calls "get_focus_runs" with {"train_id": "main", "filter": "Luminance"}
    Then the tool call should succeed
    And the tool result at "/total" should be the JSON 1
    When the MCP client calls "get_focus_runs" with {"train_id": "main", "limit": 0}
    Then the tool call should return an error
    And the error message should contain "limit must be at least 1"

  # The wheel moves before the sweep when the call names another
  # filter, and the run is recorded under that filter's name.
  Scenario: A filter argument moves the wheel and names the run
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "focus_train" with {"train_id": "main", "filter": "Ha"}
    Then the tool call should return an error
    And the simulator's filter wheel should be at position 1
    When the MCP client calls "get_focus_runs" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result at "/runs/0/filter" should be the JSON "Ha"

  # The caller going away is the cancellation: rp cancels the proxied
  # call and forwards notifications/cancelled to the provider, whose
  # put-back then runs on a token the cancellation cannot reach. The
  # recorded outcome is what separates a cancelled sweep from one that
  # merely failed — both put the focuser back — so the run is asserted
  # first and the position after it, by which time the put-back has
  # already run.
  Scenario: A cancelled sweep is recorded as cancelled and puts the focuser back
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And the focus provider is configured for train "main" with duration "3s"
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train on the simulator and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When a second MCP client starts "focus_train" with {"train_id": "main"} in the background
    And the focuser has moved away from position 25000
    And the second MCP client disconnects
    Then a focus run should be recorded for train "main" within 120 seconds
    And the tool result at "/runs/0/outcome" should be the JSON "cancelled"
    And the focuser should be back at position 25000 within 30 seconds

  # A capture step that moves a focuser the guiding train shares is
  # run with guide corrections paused, and they are resumed even
  # though the sweep failed.
  Scenario: A guide-coupled sweep pauses and resumes guiding
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "guiding"
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train sharing its focuser with an offline guiding train and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    And the stub guider should have received a pause request with full false
    And the stub guider should have received a resume request

  Scenario: The handshake is skipped when the guider reports no active loop
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "idle"
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train sharing its focuser with an offline guiding train and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    And the stub guider should not have received a pause request

  # A walk runs rp's refocus plan step by step. The first step fails
  # against the starless simulator, so the walk stops there — and the
  # focuser that step moved is put back.
  Scenario: A walk stops at its failing step and puts that step's focuser back
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "guiding"
    And the focus provider is configured for train "main" with max_attempts "1"
    And rp is running with a focus train sharing its focuser with an offline guiding train and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "focus_train" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "not enough stars"
    And the focuser should be back at position 25000 within 60 seconds
