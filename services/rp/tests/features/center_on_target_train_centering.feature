@serial
Feature: Centring through a train takes the train's centring filter and camera settings
  A `center_on_target` addressed by `train_id` whose train configures
  `centering` (`equipment.optical_trains[].centering`) takes every frame
  through the block's `filter` and in its `readout_mode`, `gain` and
  `offset`, which go to each iteration's capture as `capture`'s own
  parameters. A `readout_mode` the camera does not list is refused
  before anything moves or is exposed. When the train's filter wheel
  holds another filter, the call sets the block's filter before the
  first frame and, however the loop ends, puts back the filter it found
  before it answers; a wheel that already holds the block's filter is
  not moved. A call addressed by `camera_id` takes none of the block.

  The camera these scenarios centre through is the simulated camera,
  which lists the readout modes "Normal" and "High Gain" and keeps a
  gain and an offset. The filter wheel, whose slots are Luminance, Red,
  Green and Blue, and the mount are the simulator's. The train is
  `main`: the wheel, then the camera. The canned plate solve answers
  every frame with the target's own centre, so a centring converges at
  its first frame.

  See docs/services/rp.md § `center_on_target` Contract, "The train's
  centring settings", and § Optical Trains.

  Scenario: Every centring frame is exposed through the train's centring filter, and the wheel is put back
    Given a stub plate solver returning a canned WCS
    And rp is running with the simulated camera, a filter wheel and a mount on the simulator in train "main" centring with:
      """
      { "filter": "Luminance" }
      """
    And the mount tracking is set to true
    And an MCP client connected to rp
    When the MCP client calls "set_filter" with filter wheel "main-fw" and filter "Red"
    And the MCP client calls "sync_mount" with ra "0.7123" dec "41.269"
    And the MCP client calls center_on_target through train "main"
    And I fetch the document of center_on_target iterations[0]
    Then the tool call should succeed
    And the center_on_target result should report attempts 1
    And the document field "filter" should be "Luminance"
    And the filter wheel "main-fw" should hold "Red"

  Scenario: Every centring frame is exposed in the train's centring readout mode, gain and offset
    Given a stub plate solver returning a canned WCS
    And rp is running with the simulated camera, a filter wheel and a mount on the simulator in train "main" centring with:
      """
      { "readout_mode": "High Gain", "gain": 56, "offset": 10 }
      """
    And the mount tracking is set to true
    And an MCP client connected to rp
    When the MCP client calls "sync_mount" with ra "0.7123" dec "41.269"
    And the MCP client calls center_on_target through train "main"
    And I fetch the document of center_on_target iterations[0]
    Then the tool call should succeed
    And the document field "readout_mode_name" should be "High Gain"
    And the document field "gain" should be the number 56
    And the document field "offset" should be the number 10
    And the simulated camera's last exposure should have been in readout mode 1
    And the simulated camera's last exposure should have been at gain 56 and offset 10

  Scenario: A centring that ends in an error puts the wheel back too
    Given a stub plate solver returning error code "solve_failed" with message "no stars"
    And rp is running with the simulated camera, a filter wheel and a mount on the simulator in train "main" centring with:
      """
      { "filter": "Luminance" }
      """
    And the mount tracking is set to true
    And an MCP client connected to rp
    When the MCP client calls "set_filter" with filter wheel "main-fw" and filter "Red"
    And the MCP client calls center_on_target through train "main"
    Then the tool call should return an error
    And the error message should contain "no_solution"
    And the center_on_target iterations[0] action should be "unsolved"
    And the filter wheel "main-fw" should hold "Red"

  Scenario: A wheel that already holds the centring filter is not moved
    Given a stub plate solver returning a canned WCS
    And rp is running with the simulated camera, a filter wheel and a mount on the simulator in train "main" centring with:
      """
      { "filter": "Luminance" }
      """
    And the mount tracking is set to true
    And an MCP client connected to rp
    And the operator is subscribed to the event stream
    When the MCP client calls "set_filter" with filter wheel "main-fw" and filter "Luminance"
    And the MCP client calls "sync_mount" with ra "0.7123" dec "41.269"
    And the MCP client calls center_on_target through train "main"
    And the event stream delivers the "centering_complete" event
    Then the tool call should succeed
    And the event stream carries 1 "filter_switch" event before the "centering_complete"

  Scenario: A centring addressed by camera takes none of the train's centring settings
    Given a stub plate solver returning a canned WCS
    And rp is running with the simulated camera, a filter wheel and a mount on the simulator in train "main" centring with:
      """
      { "filter": "Luminance", "gain": 56 }
      """
    And the mount tracking is set to true
    And an MCP client connected to rp
    When the MCP client calls "set_filter" with filter wheel "main-fw" and filter "Red"
    And the MCP client calls "sync_mount" with ra "0.7123" dec "41.269"
    And the MCP client calls center_on_target with camera "sim-cam" ra 0.7123 dec 41.269 duration "100ms" tolerance_arcsec 60 max_attempts 5
    And I fetch the document of center_on_target iterations[0]
    Then the tool call should succeed
    And the document field "filter" should be "Red"
    And the document field "gain" should be the number 0

  Scenario: A centring readout mode the camera does not list is refused before anything moves
    Given a stub plate solver returning a canned WCS
    And rp is running with the simulated camera, a filter wheel and a mount on the simulator in train "main" centring with:
      """
      { "filter": "Luminance", "readout_mode": "Turbo" }
      """
    And the mount tracking is set to true
    And an MCP client connected to rp
    When the MCP client calls "set_filter" with filter wheel "main-fw" and filter "Red"
    And the MCP client calls center_on_target through train "main"
    Then the tool call should return an error
    And the error message should contain "is not one of this camera's readout modes (0: Normal, 1: High Gain)"
    And the center_on_target error should carry no iterations
    And the simulated camera should have started no exposure
    And the filter wheel "main-fw" should hold "Red"
