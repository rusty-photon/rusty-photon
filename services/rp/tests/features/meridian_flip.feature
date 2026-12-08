@serial
Feature: The meridian flip watch reports a due flip, flips the mount once acknowledged, and parks it when nobody does
  rp watches the mount for its meridian flip. Every
  equipment.mount.meridian_flip.poll_interval it reads the mount. The
  flip is due when the mount tracks on pier East or West and its driver
  predicts the other side for a slew to where it points
  (DestinationSideOfPier), or when it is on pier West past the meridian
  and its driver cannot predict its slews or can set its pier side. rp
  then emits meridian_flip_due with the side the mount is on, the side
  it flips to and the acknowledgement deadline ack_by, and emits it
  again every pass while the flip waits. get_meridian_status reports
  the watch's state as flip_state.

  acknowledge_meridian_flip is the orchestrator's word that it is ready.
  While the flip is due it answers acknowledged true and an
  operation_id at once, and rp flips the mount in the background: it
  slews the mount to where it points when the driver predicts the other
  side for that slew, otherwise sets its pier side, and ends in
  meridian_flip_complete naming the side the mount is on. At any other
  time it answers acknowledged false with the watch's state, and
  changes nothing.

  A flip nobody acknowledges by ack_by is overdue: rp emits
  meridian_flip_overdue, and the watch's safety source meridian-flip
  reads unsafe, so the safety poll parks the mount. A parked mount needs
  no flip, so the source then reads safe again.

  OmniSim's DestinationSideOfPier splits by hour angle: a target east of
  the meridian is imaged from pier West, and a slew once it has crossed
  lands on pier East. The scenarios slew the simulated mount to a point
  a few seconds east of the meridian, so it lands on pier West and the
  point crosses the meridian while the mount tracks it, and the watch
  reads every second.

  Scenario: A mount tracking across the meridian on pier West is reported due, every pass
    Given a running Alpaca simulator
    And a test webhook receiver subscribed to the events "meridian_flip_due"
    And the meridian flip watch reads every 1000 ms and waits 3600 seconds for an acknowledgement
    And rp is running with a mount on the simulator
    And the simulated mount slews onto pier West, to a point 10 seconds east of the meridian
    Then the test webhook receiver should receive a "meridian_flip_due" event within 40 seconds
    And the "meridian_flip_due" event payload field "side_of_pier" should be "west"
    And the "meridian_flip_due" event payload field "flip_to" should be "east"
    And the "meridian_flip_due" event payload should contain a "ack_by"
    And the test webhook receiver should receive 3 "meridian_flip_due" events within 40 seconds
    When the MCP client calls "get_meridian_status" with the JSON {}
    Then the tool call should succeed
    And the tool result at "/flip_state" should be the JSON "due"
    And the tool result at "/side_of_pier" should be the JSON "west"
    And the safety status should list monitor "meridian-flip" as "safe"

  Scenario: An acknowledged flip moves the mount to pier East
    Given a running Alpaca simulator
    And a test webhook receiver subscribed to the events "meridian_flip_due, meridian_flip_started, meridian_flip_complete"
    And the meridian flip watch reads every 1000 ms and waits 3600 seconds for an acknowledgement
    And rp is running with a mount on the simulator
    And the simulated mount slews onto pier West, to a point 10 seconds east of the meridian
    Then the test webhook receiver should receive a "meridian_flip_due" event within 40 seconds
    When the MCP client calls "acknowledge_meridian_flip" with the JSON {}
    Then the tool call should succeed
    And the tool result at "/acknowledged" should be the JSON true
    And the test webhook receiver should receive a "meridian_flip_complete" event within 90 seconds
    And the "meridian_flip_started" event payload field "flip_to" should be "east"
    And the "meridian_flip_complete" event payload field "side_of_pier" should be "east"
    And the "meridian_flip_complete" event payload field "method" should be "slew"
    And the simulated mount should report pier East
    When the MCP client calls "get_meridian_status" with the JSON {}
    Then the tool result at "/flip_state" should be the JSON "idle"

  Scenario: A mount tracking on pier East past the meridian is not due
    Given a running Alpaca simulator
    And a test webhook receiver subscribed to the events "meridian_flip_due"
    And the meridian flip watch reads every 1000 ms and waits 3600 seconds for an acknowledgement
    And rp is running with a mount on the simulator
    And the simulated mount slews onto pier East, to a point 30 minutes past the meridian
    Then no "meridian_flip_due" event arrives within 5000 ms
    When the MCP client calls "get_meridian_status" with the JSON {}
    Then the tool result at "/flip_state" should be the JSON "idle"
    And the tool result at "/side_of_pier" should be the JSON "east"

  Scenario: An acknowledgement with no flip due changes nothing
    Given a running Alpaca simulator
    And the meridian flip watch reads every 1000 ms and waits 3600 seconds for an acknowledgement
    And rp is running with a mount on the simulator
    And the simulated mount slews onto pier East, to a point 30 minutes past the meridian
    When the MCP client calls "acknowledge_meridian_flip" with the JSON {}
    Then the tool call should succeed
    And the tool result at "/acknowledged" should be the JSON false
    And the tool result at "/state" should be the JSON "idle"
    And the simulated mount should report pier East

  Scenario: With the watch off there is no flip to acknowledge
    Given a running Alpaca simulator
    And the meridian flip watch is off
    And rp is running with a mount on the simulator
    When the MCP client calls "acknowledge_meridian_flip" with the JSON {}
    Then the tool call should return an error
    And the error message should contain "equipment.mount.meridian_flip.enabled"

  Scenario: A flip nobody acknowledges is overdue, reads unsafe and parks the mount
    Given a running Alpaca simulator
    And a test webhook receiver subscribed to the events "meridian_flip_due, meridian_flip_overdue, safety_changed"
    And the meridian flip watch reads every 1000 ms and waits 3 seconds for an acknowledgement
    And rp is running with a mount on the simulator
    And the simulated mount slews onto pier West, to a point 10 seconds east of the meridian
    Then the test webhook receiver should receive a "meridian_flip_overdue" event within 50 seconds
    And the "meridian_flip_overdue" event payload field "side_of_pier" should be "west"
    And the "safety_changed" event payload field "monitor" should be "meridian-flip"
    And the "safety_changed" event payload field "new_state" should be "unsafe"
    And the mount should report parked on the simulator within 60 seconds
    When the safety status reports overall "safe" within 30 seconds
    Then the test webhook receiver should receive 2 "safety_changed" events within 30 seconds

  Scenario: A safety monitor may not take the watch's safety source id
    Given an rp config with a safety monitor named "meridian-flip"
    When rp attempts to start
    Then rp should fail to start
