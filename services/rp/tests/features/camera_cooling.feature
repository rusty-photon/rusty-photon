@serial
Feature: Camera cooling selects and holds a dark-library setpoint
  A camera's cooler_targets_c lists the temperatures the operator keeps dark
  libraries for: unique integers on the 5 °C grid from -40 to +15. Cooling
  is driven by two ungated MCP tools (rp.md § Camera Cooling): the workflow
  decides when to cool and when to warm, rp decides which rung.

  start_cooldown answers at once with the cameras it is driving and runs
  one cooldown pass per ladder camera in the background: rp commands the
  lowest listed rung and polls the cooler. Stabilizing within 1.0 °C of
  the rung with cooler power at or below 90 % adopts the rung and emits
  cooler_stabilized. A trajectory that flattens above the rung, or one
  that holds the rung only at pegged power, marks tonight's floor: rp
  snaps up to the lowest rung at least 3 °C above the floor. When no rung
  qualifies, the cooler is switched off, cooler_unreachable is emitted,
  and the tool has still succeeded — the night proceeds uncooled. The
  tool is idempotent: a second call leaves a running pass alone and adopts
  a cooler already regulating at a rung without re-selecting or
  re-announcing.

  start_warmup answers at once with the cameras it is warming and ramps
  each setpoint up in +5 °C steps before switching the cooler off. A
  camera with a ladder whose cooler runs though rp holds no record of
  cooling it, as after an rp restart in the night, is warmed too, from
  the setpoint its driver reports; a camera whose cooler is off and that
  rp never commanded is left alone. rp never touches a cooler on its
  own — not at startup, not on a safety transition.

  get_cooling_status answers what rp is doing with one camera's cooler,
  by camera_id or by the train_id whose camera it is: cooling from
  start_cooldown's answer until the pass ends, holding at the rung a pass
  chose or adopted, warming during a ramp, off when rp is not cooling a
  camera that has a ladder, unmanaged for a camera without one. It is how
  a workflow learns that it may take its frames, since an adopted rung is
  announced by no event.

  Every capture stamps cooler_setpoint_c and sensor_temperature_c on its
  exposure document, and cooler_power_pct from a camera that can report
  its cooler power. Cameras with an empty ladder are never touched.

  The simulator profile shipped by bdd-infra models ambient +10 °C with a
  maximum cooler delta of 40 °C: rungs above -30 stabilize with power
  headroom, while -30 itself only holds at 100 % power — tonight's floor.

  Background:
    Given a running Alpaca simulator
    And cooling is tuned for test speed

  Scenario: The lowest reachable rung is adopted and announced
    Given a test webhook receiver subscribed to "cooler_stabilized"
    And rp is running with a camera with cooler targets "-10, 5" on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    Then the tool call should succeed
    And the tool result cameras should be exactly "main-cam"
    And the test webhook receiver should receive a "cooler_stabilized" event
    And the "cooler_stabilized" event payload field "target_c" should be the number -10
    And the camera cooler should be on

  Scenario: A rung holding only at pegged power snaps up to the next rung
    Given a test webhook receiver subscribed to "cooler_stabilized"
    And rp is running with a camera with cooler targets "-30, -10" on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    Then the test webhook receiver should receive a "cooler_stabilized" event
    And the "cooler_stabilized" event payload field "target_c" should be the number -10
    And the "cooler_stabilized" event payload should contain a "floor_c"

  Scenario: No reachable rung switches the cooler off and the tool still succeeds
    Given a test webhook receiver subscribed to "cooler_unreachable"
    And rp is running with a camera with cooler targets "-30" on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    Then the tool call should succeed
    And the tool result cameras should be exactly "main-cam"
    And the test webhook receiver should receive a "cooler_unreachable" event
    And the "cooler_unreachable" event payload field "warmest_target_c" should be the number -30
    And the camera cooler should be off

  Scenario: Captured frames stamp the chosen setpoint, the sensor temperature and the cooler power
    Given a test webhook receiver subscribed to "cooler_stabilized"
    And rp is running with a camera with cooler targets "-10" on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    Then the test webhook receiver should receive a "cooler_stabilized" event
    When the MCP client calls "capture" with camera "main-cam" for 100 ms
    And I fetch the document for the captured document_id
    Then the document field "cooler_setpoint_c" should be the number -10
    And the document should carry a numeric "sensor_temperature_c"
    And the document should carry a numeric "cooler_power_pct"

  Scenario: A second start_cooldown adopts the held rung without re-selecting
    Given a test webhook receiver subscribed to "cooler_stabilized"
    And rp is running with a camera with cooler targets "-10, 5" on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    And the test webhook receiver has received a "cooler_stabilized" event
    And the MCP client calls tool "start_cooldown"
    Then the tool call should succeed
    And the tool result cameras should be exactly "main-cam"
    # A fresh pass would re-announce within about 1.5 s under the fast
    # profile; adoption announces nothing.
    When the MCP client stays idle for 3 seconds
    Then the test webhook receiver should have received 1 "cooler_stabilized" events
    And the camera cooler should be on

  Scenario: get_cooling_status reports the rung a train's camera holds
    Given a test webhook receiver subscribed to "cooler_stabilized"
    And rp is running with imaging train "main" of a camera with cooler targets "-10, 5" on the simulator
    And an MCP client connected to rp
    When the MCP client calls "get_cooling_status" with the JSON {"train_id": "main"}
    Then the tool result "state" should be "off"
    And the tool result "setpoint_c" should be null
    When the MCP client calls tool "start_cooldown"
    And the test webhook receiver has received a "cooler_stabilized" event
    And the MCP client calls "get_cooling_status" with the JSON {"train_id": "main"}
    Then the tool result "camera_id" should be "main-cam"
    And the tool result "state" should be "holding"
    And the tool result at "/setpoint_c" should be the JSON -10.0

  Scenario: get_cooling_status reports a camera no rung was reachable for as off
    Given a test webhook receiver subscribed to "cooler_unreachable"
    And rp is running with a camera with cooler targets "-30" on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    And the test webhook receiver has received a "cooler_unreachable" event
    And the MCP client calls "get_cooling_status" with the JSON {"camera_id": "main-cam"}
    Then the tool result "state" should be "off"
    And the tool result "setpoint_c" should be null

  Scenario: get_cooling_status reports a camera with an empty ladder as unmanaged
    Given rp is running with a camera with no cooler targets on the simulator
    And an MCP client connected to rp
    When the MCP client calls "get_cooling_status" with the JSON {"camera_id": "main-cam"}
    Then the tool result "state" should be "unmanaged"

  Scenario: get_cooling_status refuses a camera rp does not know
    Given rp is running with a camera with no cooler targets on the simulator
    And an MCP client connected to rp
    When the MCP client calls "get_cooling_status" with the JSON {"camera_id": "no-such-cam"}
    Then the tool call should return an error
    And the error message should contain "camera not found: no-such-cam"

  Scenario: start_warmup ramps the cooler warm and switches it off
    Given a test webhook receiver subscribed to "cooler_warmup_started" and "cooler_warmup_complete"
    And rp is running with a camera with cooler targets "5" on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    And the camera cooler becomes on
    And the MCP client calls tool "start_warmup"
    Then the tool call should succeed
    And the tool result cameras should be exactly "main-cam"
    And the test webhook receiver should receive a "cooler_warmup_started" event
    And the test webhook receiver should receive a "cooler_warmup_complete" event
    And the camera cooler should be off

  Scenario: start_warmup warms a laddered camera whose cooler runs though rp never commanded it
    Given a test webhook receiver subscribed to "cooler_warmup_started" and "cooler_warmup_complete"
    And rp is running with a camera with cooler targets "5" on the simulator
    And an MCP client connected to rp
    When another client switches the simulator camera's cooler on
    And the MCP client calls tool "start_warmup"
    Then the tool call should succeed
    And the tool result cameras should be exactly "main-cam"
    And the test webhook receiver should receive a "cooler_warmup_started" event
    And the test webhook receiver should receive a "cooler_warmup_complete" event
    And the camera cooler should be off

  Scenario: start_warmup leaves a camera rp never commanded alone
    Given a test webhook receiver subscribed to "cooler_warmup_started" and "cooler_warmup_complete"
    And rp is running with a camera with cooler targets "-10" on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_warmup"
    Then the tool call should succeed
    And the tool result cameras should be empty
    And the camera cooler should be off
    And the test webhook receiver should not have received any events

  Scenario: A camera with an empty ladder is never cooled
    Given a test webhook receiver subscribed to "cooler_stabilized" and "cooler_unreachable"
    And rp is running with a camera with no cooler targets on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    Then the tool call should succeed
    And the tool result cameras should be empty
    And the camera cooler should be off
    And the test webhook receiver should not have received any events
