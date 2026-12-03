@serial
Feature: Building the guide camera's dark library
  guide-darks serves `build_guide_darks` and `get_guide_darks` through
  rp's catalog, both ungated (docs/services/guide-darks.md § Tools). A
  build checks everything before anything moves: the train is rp's
  guiding train, the guider has read its camera and is idle, the guider's
  camera is the train's camera (the UniqueID the guider reports is the
  one rp's session bound), and every exposure lies within the camera's
  range. A refusal moves no cover and takes no dark.

  Then it closes the guiding train's cover and turns its panel off, and
  takes `frames` darks of each exposure with rp's `capture`, shortest
  first, at the binning, the gain and the offset the guider's frames are
  taken at. The exposure the guider takes its frames at is always among
  them. It sends the mean of each exposure's darks to the guider, which
  maps the master's defects and serves the master to every loop at that
  exposure. A cover that started open is reopened at the end, on every
  exit; one that started closed stays closed, and so does one that rp
  refuses to reopen because conditions are unsafe. A train with no cover
  calibrator moves no cover: the operator has covered the guide scope,
  and the result says so.

  A failed capture ends the build: the result names its exposure and
  each one after it in `failed`, and keeps the masters already sent in
  `built`. Partial success is a normal result, not a tool error. A
  guider asked to loop in the middle of a build, a client of the camera
  outside rp, ends it so: rp refuses the next dark while the guider is not
  idle, and a dark already exposing can be spoiled by the guider's own
  exposure first. A
  cancelled build puts the cover back, and the masters already sent stay
  in the guider's library.

  The simulated rig of each scenario: guide-simulator-alpaca's camera, a
  320 × 240 monochrome sensor with 12 hot pixels that keeps a gain and an
  offset and implements no ReadoutMode, and its mount; the guider on
  both, exposing for 200 ms at binning 1; OmniSim's cover calibrator and
  safety monitor; and rp, whose guiding train `guide` holds the cover
  calibrator `flat-panel` and the simulated camera `guide-cam`, with
  guide-darks registered. OmniSim's cover darkens no simulated camera, so
  a scenario that takes darks covers the simulated camera itself, as the
  closed cover would: it then renders no star and no sky, only its bias,
  its noise and its hot pixels.

  Background:
    Given the simulated camera and mount, the camera with 12 hot pixels
    And a running Alpaca simulator

  Scenario: Both tools are in rp's catalog, ungated
    Given a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator and guide-darks registered
    When the MCP client lists available tools
    Then the tool list should include "build_guide_darks"
    And the tool list should include "get_guide_darks"
    And the safety status should not list "build_guide_darks" as gated
    And the safety status should not list "get_guide_darks" as gated

  Scenario: A build closes the cover, takes the darks at the guider's settings and reopens the cover
    Given the cover starts open
    And the guider's configuration sets the camera's gain to 30 and its offset to 10
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator and guide-darks registered
    And the simulated camera is covered
    When the MCP client calls "build_guide_darks" with {"train_id": "guide", "exposures": ["400ms"], "frames": 3}
    Then the tool call should succeed
    And the build should have built masters of "200ms" and "400ms", each of 3 darks
    And the tool result "/settings" should be the JSON {"binning": 1, "gain": 30, "offset": 10, "readout_mode": null}
    And the tool result "/failed" should be the JSON []
    And the tool result "/cover" should be "reopened"
    And the simulated camera should have taken 6 exposures, each at binning 1
    And the cover should be open
    And the calibrator panel should be off

  Scenario: A cover that started closed is left closed
    Given the cover starts closed
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator and guide-darks registered
    And the simulated camera is covered
    When the MCP client calls "build_guide_darks" with {"train_id": "guide", "exposures": ["200ms"], "frames": 3}
    Then the tool call should succeed
    And the tool result "/cover" should be "closed"
    And the cover should be closed

  Scenario: The masters map the camera's hot pixels and serve the guider's loop
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator and guide-darks registered
    And the simulated camera is covered
    When the MCP client calls "build_guide_darks" with {"train_id": "guide", "exposures": ["400ms"], "frames": 3}
    And the MCP client calls "get_guide_darks" with {}
    Then the tool result should list masters of "200ms" and "400ms"
    And the guider's master of "200ms" should hold each hot pixel of the simulated camera among its defects
    When the simulated camera is uncovered
    And a client asks the guider to loop
    Then the guider's stats should report the master of "200ms" in use

  Scenario: A train without a cover calibrator moves no cover and says so
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train of its own and guide-darks registered
    And the simulated camera is covered
    When the MCP client calls "build_guide_darks" with {"train_id": "guide", "exposures": ["200ms"], "frames": 3}
    Then the tool call should succeed
    And the tool result "/cover" should be "none"
    And the build should have built masters of "200ms", each of 3 darks
    And the cover should be open

  Scenario: A train that is not the guiding train is refused before anything moves
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator, an imaging train on the simulator's camera and guide-darks registered
    When the MCP client calls "build_guide_darks" with {"train_id": "main"}
    Then the error message should be "train 'main' is not a guiding train"
    And the cover should be open
    And the simulated camera should have taken no exposure

  Scenario: A guider that is not idle refuses the build before anything moves
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator and guide-darks registered
    And the guider is looping
    When the MCP client calls "build_guide_darks" with {"train_id": "guide"}
    Then the error message should be "the guider is looping; darks are taken while it is idle"
    And the cover should be open
    And the guider's library should hold no master

  Scenario: A guider on another camera refuses the build before anything moves
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulator's camera in a guiding train behind the cover calibrator and guide-darks registered
    When the MCP client calls "build_guide_darks" with {"train_id": "guide"}
    Then the error message should start with "the guider's camera is '"
    And the error message should contain "and train 'guide''s camera 'guide-cam' is '"
    And the cover should be open
    And the simulated camera should have taken no exposure

  Scenario: An exposure beyond the camera's range refuses the build before anything moves
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator and guide-darks registered
    When the MCP client calls "build_guide_darks" with {"train_id": "guide", "exposures": ["2h"]}
    Then the error message should be "exposure 2h is above the camera's maximum 1h"
    And the cover should be open
    And the simulated camera should have taken no exposure

  Scenario: A build goes on through the unsafe transition, and leaves the cover closed when rp refuses to reopen it
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator, a safety monitor and guide-darks registered
    And the simulated camera is covered
    When a second MCP client starts "build_guide_darks" with {"train_id": "guide", "exposures": ["1s", "2s"], "frames": 3} in the background
    And the guider's library holds a master of "200ms"
    And the safety monitor reports unsafe
    And the safety status reports overall "unsafe" within 30 seconds
    And the background build answers
    Then the tool call should succeed
    And the build should have built masters of "200ms", "1s" and "2s", each of 3 darks
    And the tool result "/cover" should be "closed"
    And the tool result "/warnings" should contain an entry mentioning "open_cover was refused"
    And the cover should be closed

  Scenario: A guider started mid-build ends the build at its next dark, and the masters already sent are kept
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator and guide-darks registered
    And the simulated camera is covered
    When a second MCP client starts "build_guide_darks" with {"train_id": "guide", "exposures": ["1s", "2s"], "frames": 3} in the background
    And the guider's library holds a master of "200ms"
    And a client asks the guider to loop
    And the background build answers
    Then the tool call should succeed
    And the build should have built masters of "200ms", each of 3 darks
    And the tool result "/failed/0/exposure" should be "1s"
    And the tool result "/failed/0/error" should contain "capture: "
    And the tool result "/failed/1" should be the JSON {"exposure": "2s", "error": "not taken: the build ended when a dark of 1s failed"}
    And the tool result "/cover" should be "reopened"
    And the cover should be open

  Scenario: A cancelled build reopens the cover, and the masters already sent are kept
    Given the cover starts open
    And a guider on the simulated camera and mount
    And rp is running with the simulated camera in a guiding train behind the cover calibrator and guide-darks registered
    And the simulated camera is covered
    When a second MCP client starts "build_guide_darks" with {"train_id": "guide", "exposures": ["1s", "2s"], "frames": 3} in the background
    And the guider's library holds a master of "200ms"
    And the second MCP client disconnects
    Then the cover should be open within 30 seconds
    And the guider's library should hold the master of "200ms" alone
