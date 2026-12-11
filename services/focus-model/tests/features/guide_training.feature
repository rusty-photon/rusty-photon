@serial
Feature: Sweeps through the guide camera, and the run's train lease
  A sweep through the guide camera is a focus_train step whose run
  train is the guiding train, or a sweep of determine_filter_offsets
  addressed to the guiding train. It sweeps the guiding train's own
  focuser and captures through the guide camera. Before the first such
  sweep the provider reads the guider's state and stops it in any state
  but idle; after the walk, or after the procedure, when what it stopped
  was a run (guiding, paused, star_lost, calibrating), it re-centres the
  target with center, rp's center_on_target arguments, and starts
  guiding again, on a run that focused and on one that failed. A loop
  is stopped and not started again. A re-centre that fails leaves
  guiding stopped. A guider whose state cannot be read stops the call
  before the sweep moves anything.

  Every run, on any train, runs under one rp train lease, which holds
  its trains' devices and the mount against every other caller. A call
  that carries lease_id runs every call under the caller's lease and
  takes and releases no lease of its own. A call without one takes one
  lease before anything moves, on every train the run reaches and the
  train center names, claiming the mount, and releases it after the
  put-back, the re-centre and the start, before the call answers. A
  lease another workflow holds refuses that acquire at once, and the
  call fails with rp's refusal, naming that lease's holder, before
  anything moves. The offsets procedure holds one lease across every
  sweep, and stops guiding once for all of them. A guiding train whose
  terminal focuser an imaging train also has has no focuser of its own:
  rp's refocus plan refuses it, so focus_train on it is refused, and it
  has no offsets of its own, so the procedure on it is refused, both
  before anything moves.

  The guiding train's camera here is the simulator's camera, a roster
  camera of rp's like any other, so the sweep takes real frames. They
  are starless (the provider's train block pins a detection threshold
  no simulator frame clears), so every sweep ends in not_enough_stars
  and puts the focuser back. The guider is the stub guider, which
  answers the guider's contract and records every request. Its camera
  is the simulator's camera, so the check rp makes of the guider's
  devices before a start passes. rp has no plate solver here, so a
  re-centre fails.

  Scenario: The offsets procedure on a guiding train whose focuser the imaging train has is refused before anything moves
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "idle"
    And rp is running with a focus train sharing its focuser with an offline guiding train and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "determine_filter_offsets" with {"train_id": "guide"}
    Then the tool call should return an error
    And the error message should contain "guiding train 'guide' has no focuser of its own: its terminal focuser 'main-focuser' is in train 'main', whose sweep focuses it"
    And the focuser should still be at position 25000

  Scenario: focus_train on a guiding train whose focuser the imaging train has is refused before anything moves
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "idle"
    And rp is running with a focus train sharing its focuser with an offline guiding train and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "focus_train" with {"train_id": "guide"}
    Then the tool call should return an error
    And the error message should contain "guiding train 'guide' has no focuser of its own: its terminal focuser 'main-focuser' is in train 'main', whose sweep focuses it"
    And the focuser should still be at position 25000

  Scenario: A sweep through the guide camera with the guider idle sends it nothing but reads through both its attempts
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "idle"
    And the stub guider's camera is the simulator's camera
    And the focus provider is configured for train "guide" with max_attempts "2"
    And rp is running with a guiding train on its own focuser behind the simulator's camera and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "focus_train" with {"train_id": "guide"}
    Then the tool call should return an error
    And the error message should contain "not enough stars"
    And the error message should contain "attempts: 2"
    And the focuser should be back at position 25000 within 60 seconds
    And the stub guider should have received state reads and no other request
    And a focus run should be recorded for train "guide" within 10 seconds
    When the MCP client calls "list_train_leases" with {}
    Then the tool result "/leases" should have 0 entries
    When the MCP client calls "start_guiding" with {}
    Then the tool result at "/state" should be the JSON "guiding"

  Scenario Outline: A guider in the run state <state> is stopped before the sweep and started again after it
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "<state>"
    And the stub guider's camera is the simulator's camera
    And rp is running with a guiding train on its own focuser behind the simulator's camera and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "focus_train" with {"train_id": "guide"}
    Then the tool call should return an error
    And the error message should contain "not enough stars"
    And the focuser should be back at position 25000 within 60 seconds
    And the stub guider should have received 1 request to "/guiding/stop"
    And the stub guider should have received 1 request to "/guiding/start"
    And the stub guider's stop should have come before its start
    And the stub guider should be in state "guiding"
    And a focus run should be recorded for train "guide" within 10 seconds
    When the MCP client calls "list_train_leases" with {}
    Then the tool result "/leases" should have 0 entries

    Examples:
      | state     |
      | guiding   |
      | star_lost |

  Scenario: A looping guider is stopped before the sweep and not started again
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "looping"
    And the stub guider's camera is the simulator's camera
    And rp is running with a guiding train on its own focuser behind the simulator's camera and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "focus_train" with {"train_id": "guide"}
    Then the tool call should return an error
    And the error message should contain "not enough stars"
    And the focuser should be back at position 25000 within 60 seconds
    And the stub guider should have received 1 request to "/guiding/stop"
    And the stub guider should have received 0 requests to "/guiding/start"
    And the stub guider should be in state "idle"

  Scenario: A re-centre that fails after the sweep leaves guiding stopped and is named after the sweep's error
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "guiding"
    And the stub guider's camera is the simulator's camera
    And rp is running with a guiding train on its own focuser behind the simulator's camera and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    When the MCP client calls "focus_train" with {"train_id": "guide", "center": {"train_id": "guide", "ra": 5.5, "dec": -5.4, "duration": "1s", "tolerance_arcsec": 30.0, "max_attempts": 1}}
    Then the tool call should return an error
    And the error message should contain "not enough stars"
    And the error message should contain "; the target could not be re-centred after the sweep through the guide camera: "
    And the error message should contain "; guiding was left stopped"
    And the focuser should be back at position 25000 within 60 seconds
    And the stub guider should have received 1 request to "/guiding/stop"
    And the stub guider should have received 0 requests to "/guiding/start"
    And the stub guider should be in state "idle"
    When the MCP client calls "list_train_leases" with {}
    Then the tool result "/leases" should have 0 entries

  Scenario: A guider whose state cannot be read stops the call before the sweep moves anything
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "guiding"
    And the stub guider's camera is the simulator's camera
    And rp is running with a guiding train on its own focuser behind the simulator's camera and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    And the stub guider answers every state read with the error "internal" "the guider lost its camera"
    When the MCP client calls "focus_train" with {"train_id": "guide"}
    Then the tool call should return an error
    And the error message should contain "the guider lost its camera"
    And the focuser should still be at position 25000
    And the stub guider should have received 0 requests to "/guiding/stop"
    And the stub guider should have received 0 requests to "/guiding/start"

  Scenario: A run under the caller's lease runs every call under it, and leaves that lease held
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "idle"
    And the stub guider's camera is the simulator's camera
    And rp is running with a guiding train on its own focuser behind the simulator's camera and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    And the MCP client holds rp's train lease "night-lease" on train "guide" claiming the mount for holder "night"
    When the MCP client calls "focus_train" with {"train_id": "guide", "lease_id": "night-lease"}
    Then the tool call should return an error
    And the error message should contain "not enough stars"
    And the focuser should be back at position 25000 within 60 seconds
    When the MCP client calls "list_train_leases" with {}
    Then the tool result "/leases" should have 1 entries
    And the tool result at "/leases/0/holder" should be the JSON "night"

  Scenario: A run without a lease is refused while another workflow's lease holds its train, naming that lease, before anything moves
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "idle"
    And the stub guider's camera is the simulator's camera
    And rp is running with a guiding train on its own focuser behind the simulator's camera and focus-model registered as a tool provider
    And an MCP client connected to rp
    And the focuser is at position 25000
    And the MCP client holds rp's train lease "dark-lease" on train "guide" for holder "guide-darks"
    When the MCP client calls "focus_train" with {"train_id": "guide"}
    Then the tool call should return an error
    And the error message should contain "acquire_train_lease: "
    And the error message should contain "is held by lease"
    And the error message should contain "(guide-darks)"
    And the focuser should still be at position 25000

  Scenario: The offsets procedure on a guiding train stops guiding once for all its sweeps, under one lease, and starts it again at the end
    Given rp's data_directory is pinned to a fresh tempdir
    And a running Alpaca simulator
    And a stub guider in state "guiding"
    And the stub guider's camera is the simulator's camera
    And the focus provider is configured for train "guide" with max_attempts "1"
    And rp is running with a guiding train on its own focuser and filter wheel behind the simulator's camera and focus-model registered as a tool provider
    And an MCP client connected to rp
    When the MCP client calls "determine_filter_offsets" with {"train_id": "guide", "rounds": 1}
    Then the tool call should return an error
    And the error message should contain "no filter was measured against 'Luminance'"
    And the stub guider should have received 1 request to "/guiding/stop"
    And the stub guider should have received 1 request to "/guiding/start"
    And the stub guider's stop should have come before its start
    And the simulator's filter wheel should be at position 0
    When the MCP client calls "get_focus_runs" with {"train_id": "guide"}
    Then the tool result at "/total" should be the JSON 3
    When the MCP client calls "list_train_leases" with {}
    Then the tool result "/leases" should have 0 entries
