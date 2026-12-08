@serial
Feature: The cooldown pass starts at the coldest rung the ambient leaves reachable
  A camera configured with cooler_max_delta_c, the most its cooler pulls
  the sensor below ambient on its best night, has an ambient preflight
  (rp.md § Ambient preflight). Before start_cooldown's pass commands
  anything, rp reads the ambient: the temperature probe of a focuser in
  the camera's optical train, and the first observing-conditions device
  whose temperature reading is not known to be stale. Both readings
  present means their mean is the ambient; one present means it alone
  is. A reading is known stale when its device's TimeSinceLastUpdate
  answers more than cooling.ambient_max_age (10 minutes by default); an
  age that does not answer leaves the reading in use.

  The pass starts at the lowest rung at or above ambient −
  ambient_margin_c − cooler_max_delta_c + regulation_margin_c (2 °C and
  3 °C by default). Ambient only picks where the pass starts: when no
  rung reaches that bound, rp warns at once and starts at the warmest
  rung, and the pass still decides. A camera without cooler_max_delta_c,
  or with no ambient reading, starts at the lowest rung. The ambient a
  pass started from rides cooler_stabilized and cooler_unreachable as
  ambient_c.

  The simulator profile shipped by bdd-infra models ambient +10 °C with a
  maximum cooler delta of 40 °C: -10 stabilizes with power headroom,
  while -30 holds only at 100 % power. A pass started at -30 therefore
  measures a floor and snaps up to -10, so its cooler_stabilized carries
  floor_c; a pass started at -10 measures none. The focuser probe and the
  weather station are in-process Alpaca stubs answering what each
  scenario scripts.

  Background:
    Given a running Alpaca simulator
    And cooling is tuned for test speed

  # 10 − 2 − 30 + 3 = −19: −30 is out of reach, −10 qualifies.
  Scenario: A weather reading starts the pass at the coldest rung it leaves reachable
    Given a test webhook receiver subscribed to "cooler_stabilized"
    And a weather station reporting 10.0 °C, updated 4 seconds ago
    And rp is running with a camera with cooler targets "-30, -10" and a cooler max delta of 30 °C on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    Then the tool call should succeed
    And the test webhook receiver should receive a "cooler_stabilized" event
    And the "cooler_stabilized" event payload field "target_c" should be the number -10
    And the "cooler_stabilized" event payload field "ambient_c" should be the number 10
    And the "cooler_stabilized" event payload should not contain a "floor_c"

  Scenario: A focuser probe in the camera's train is the ambient without a weather station
    Given a test webhook receiver subscribed to "cooler_stabilized"
    And a focuser probe in the camera's train reporting 10.0 °C
    And rp is running with a camera with cooler targets "-30, -10" and a cooler max delta of 30 °C on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    Then the test webhook receiver should receive a "cooler_stabilized" event
    And the "cooler_stabilized" event payload field "target_c" should be the number -10
    And the "cooler_stabilized" event payload field "ambient_c" should be the number 10
    And the "cooler_stabilized" event payload should not contain a "floor_c"

  Scenario: The train probe and the weather station average into the ambient
    Given a test webhook receiver subscribed to "cooler_stabilized"
    And a focuser probe in the camera's train reporting 6.0 °C
    And a weather station reporting 14.0 °C, updated 4 seconds ago
    And rp is running with a camera with cooler targets "-30, -10" and a cooler max delta of 30 °C on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    Then the test webhook receiver should receive a "cooler_stabilized" event
    And the "cooler_stabilized" event payload field "target_c" should be the number -10
    And the "cooler_stabilized" event payload field "ambient_c" should be the number 10

  # Starfront's site weather station answers TimeSinceLastUpdate with a
  # bare HTTP 500.
  Scenario: A weather reading whose age does not answer is used
    Given a test webhook receiver subscribed to "cooler_stabilized"
    And a weather station reporting 10.0 °C, whose update age answers HTTP 500
    And rp is running with a camera with cooler targets "-30, -10" and a cooler max delta of 30 °C on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    Then the test webhook receiver should receive a "cooler_stabilized" event
    And the "cooler_stabilized" event payload field "target_c" should be the number -10
    And the "cooler_stabilized" event payload field "ambient_c" should be the number 10
    And the "cooler_stabilized" event payload should not contain a "floor_c"

  Scenario: A weather reading known to be stale is not used, and the pass starts at the lowest rung
    Given a test webhook receiver subscribed to "cooler_stabilized"
    And a weather station reporting 10.0 °C, updated 900 seconds ago
    And rp is running with a camera with cooler targets "-30, -10" and a cooler max delta of 30 °C on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    Then the test webhook receiver should receive a "cooler_stabilized" event
    And the "cooler_stabilized" event payload field "target_c" should be the number -10
    And the "cooler_stabilized" event payload should contain a "floor_c"
    And the "cooler_stabilized" event payload should not contain a "ambient_c"
    And rp's log holds a WARN line naming "no ambient reading"

  # 40 − 2 − 30 + 3 = 11: no rung reaches it. The station reads warmer
  # than the simulator's air, so the warmest rung holds after all.
  Scenario: No rung plausibly reachable warns at once, and the pass at the warmest rung still decides
    Given a test webhook receiver subscribed to "cooler_stabilized"
    And a weather station reporting 40.0 °C, updated 4 seconds ago
    And rp is running with a camera with cooler targets "-30, -10" and a cooler max delta of 30 °C on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    Then rp's log holds a WARN line naming "no dark-library rung plausibly reachable"
    And the test webhook receiver should receive a "cooler_stabilized" event
    And the "cooler_stabilized" event payload field "target_c" should be the number -10
    And the "cooler_stabilized" event payload field "ambient_c" should be the number 40

  Scenario: A camera without a cooler max delta starts at the lowest rung whatever the weather
    Given a test webhook receiver subscribed to "cooler_stabilized"
    And a weather station reporting 10.0 °C, updated 4 seconds ago
    And rp is running with a camera with cooler targets "-30, -10" on the simulator
    And an MCP client connected to rp
    When the MCP client calls tool "start_cooldown"
    Then the test webhook receiver should receive a "cooler_stabilized" event
    And the "cooler_stabilized" event payload field "target_c" should be the number -10
    And the "cooler_stabilized" event payload should contain a "floor_c"
    And the "cooler_stabilized" event payload should not contain a "ambient_c"
