@serial
Feature: Capture keeps a camera's shutter closed for a dark and a bias
  `capture` starts a `Dark` or a `Bias` with `StartExposure`'s `Light`
  false, and a `Light`, a `Flat` or an untyped capture with `Light`
  true. So a camera with a mechanical shutter keeps it closed through a
  dark or a bias, and opens it for the rest. A camera with no shutter
  ignores `Light`, as ASCOM requires of a camera whose `HasShutter` is
  false.

  The simulated camera these scenarios capture through has no shutter:
  it takes every exposure whatever its `Light`, and records the `Light`
  each exposure was started with. No file naming pattern is configured,
  so a typed frame keeps the flat `<uuid8>.fits` name.

  See docs/services/rp.md § Capture Tool Details, "Shutter".

  Scenario Outline: A <frame_type> frame is started with Light <light>
    Given rp is running with the simulated camera and no naming templates configured
    And the MCP client has added a target named "M33" at ra_hours 1.4642 dec_degrees 30.6602
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms, the added target, and frame_type "<frame_type>"
    Then the tool call should succeed
    And the simulated camera's last exposure should have been started with Light <light>

    Examples:
      | frame_type | light |
      | Light      | true  |
      | Flat       | true  |
      | Dark       | false |
      | Bias       | false |

  Scenario: An untyped capture is started with Light true
    Given rp is running with the simulated camera and no naming templates configured
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms
    Then the tool call should succeed
    And the simulated camera's last exposure should have been started with Light true
