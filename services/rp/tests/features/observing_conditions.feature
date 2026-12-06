Feature: Observing conditions on demand
  get_observing_conditions reads every configured observing-conditions
  device now and answers one entry per device, in config order, always:
  its id, whether rp's session to it is connected, and every sensor it
  reports, under the names and in the units a frame's rig state records
  them (capture_rig_state.feature). seconds_since_update is the
  device's ASCOM TimeSinceLastUpdate for the empty sensor name, the
  seconds since any of its sensors last updated.

  A sensor the driver does not implement, a read that fails or does not
  answer within 3 seconds, and a value that is not finite are left out:
  absent means no reading. A device rp is not connected to, or one
  disconnect_device holds out, answers only its id and connected false,
  so no entry moves when another device goes down. The call is never a
  tool error, moves nothing and takes no lease.

  The weather station is an in-process Alpaca stub that answers each
  ASCOM property as the scenario scripts it. A property it is given no
  answer for answers NOT_IMPLEMENTED, as a driver without that sensor
  does, and it answers TimeSinceLastUpdate for the empty sensor name
  only.

  Scenario: A weather station answers every sensor it reports and leaves out the ones it lacks
    Given a stub Alpaca service hosting an observing conditions device answering:
      | property            | answer          |
      | Temperature         | 18.7            |
      | Humidity            | 88.2            |
      | DewPoint            | 16.7            |
      | Pressure            | 956.0           |
      | CloudCover          | not implemented |
      | RainRate            | 0.0             |
      | SkyBrightness       | 0.0             |
      | SkyQuality          | not implemented |
      | SkyTemperature      | -7.4            |
      | StarFWHM            | not implemented |
      | WindDirection       | 298.0           |
      | WindSpeed           | 0.0             |
      | WindGust            | 1.2             |
      | TimeSinceLastUpdate | 4.0             |
    And rp is configured with an observing conditions device on the stub service
    When rp starts
    And the MCP client calls "get_observing_conditions" with the JSON {}
    Then the tool call should succeed
    And the tool result at "/observing_conditions" should hold 1 entry
    And the tool result at "/observing_conditions/0" should carry these fields:
      | field                  | json           |
      | id                     | "stub-weather" |
      | connected              | true           |
      | seconds_since_update   | 4.0            |
      | temperature_c          | 18.7           |
      | humidity_pct           | 88.2           |
      | dew_point_c            | 16.7           |
      | pressure_hpa           | 956.0          |
      | rain_rate_mm_per_hour  | 0.0            |
      | sky_brightness_lux     | 0.0            |
      | sky_temperature_c      | -7.4           |
      | wind_direction_degrees | 298.0          |
      | wind_speed_m_per_s     | 0.0            |
      | wind_gust_m_per_s      | 1.2            |

  # Starfront's site weather station answers TimeSinceLastUpdate with a
  # bare HTTP 500, which the "HTTP 500" row reproduces.
  Scenario: A sensor whose read fails or goes unanswered is left out, and the call still answers
    Given a stub Alpaca service hosting an observing conditions device answering:
      | property            | answer    |
      | Temperature         | 18.7      |
      | Humidity            | an error  |
      | WindGust            | no answer |
      | TimeSinceLastUpdate | HTTP 500  |
    And rp is configured with an observing conditions device on the stub service
    When rp starts
    And the MCP client calls "get_observing_conditions" with the JSON {}
    Then the tool call should succeed
    And the tool result at "/observing_conditions" should be the JSON [{"id": "stub-weather", "connected": true, "temperature_c": 18.7}]

  Scenario: A device rp cannot reach keeps its place in config order, marked not connected
    Given rp is configured with an observing conditions device at "http://localhost:1" device 0
    And a stub Alpaca service hosting an observing conditions device answering:
      | property    | answer |
      | Temperature | 18.7   |
    And rp is configured with an observing conditions device on the stub service
    When rp starts
    And the MCP client calls "get_observing_conditions" with the JSON {}
    Then the tool call should succeed
    And the tool result at "/observing_conditions" should be the JSON [{"id": "main-oc", "connected": false}, {"id": "stub-weather", "connected": true, "temperature_c": 18.7}]

  Scenario: A device disconnect_device holds out answers not connected
    Given a stub Alpaca service hosting an observing conditions device answering:
      | property    | answer |
      | Temperature | 18.7   |
    And rp is configured with an observing conditions device on the stub service
    When rp starts
    And the MCP client calls "disconnect_device" with the JSON {"device_id": "stub-weather"}
    And the MCP client calls "get_observing_conditions" with the JSON {}
    Then the tool call should succeed
    And the tool result at "/observing_conditions" should be the JSON [{"id": "stub-weather", "connected": false}]

  Scenario: With no observing-conditions device configured the list is empty
    When rp starts
    And the MCP client calls "get_observing_conditions" with the JSON {}
    Then the tool call should succeed
    And the tool result at "/observing_conditions" should be the JSON []
