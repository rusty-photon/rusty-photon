@serial
Feature: Capture threads target identity into the file-naming template
  `capture` accepts two optional parameters: `target` (a slug) and
  `frame_type` (`Light`/`Dark`/`Flat`/`Bias`). `frame_type` stamps the
  exposure document's `target`/`frame_type` fields; omitted, both stay
  unset and `capture` writes a flat `<doc_uuid_8>.fits` regardless of
  `target`.

  The templated on-disk path is a **separate** switch:
  `session.file_naming_pattern`. Configured, `capture` renders
  `session.directory_pattern` (defaulting to
  `"{target}/{night_date}/{frame_type}"`) then `file_naming_pattern`
  into the final path, then appends the document's UUID-8 after the
  rendered filename (`<pattern>_<uuid8>.fits`): the suffix is rp's
  reverse-lookup key, not a template token. Unconfigured, a
  `frame_type` capture still
  records what the frame is and what it is of — it just keeps the flat
  name, and with nothing on disk to attribute, derives no progress
  (rp.md § Progress derivation).

  `frame_type: Light` requires `target`: the slug is resolved against
  the target store, an unknown slug errors, and the resolved
  `slug`/`display_name`/`ra_hours`/`dec_degrees` are denormalized onto
  the exposure document's `target` field. `Dark`/`Flat`/`Bias` frames
  don't image a sky object, so an omitted `target` falls back to a
  reserved slug equal to the lowercased frame type (`"dark"`/`"flat"`/
  `"bias"`) — a shared bucket per calibration type, `display_name`/
  `ra_hours`/`dec_degrees` left unset since it names no real
  target-store row. The target is resolved before the exposure starts:
  an invalid, unknown or missing target is refused with no
  `exposure_started` event, so a bad slug costs no exposure.
  `{frame_number}` is derived, not stored: `capture`
  scans the target's directory for existing frames sharing the same
  `(filter, binning, exposure_duration)` sub-spec and uses `count + 1`.

  `{filter}`/`{filter_position}` read the resolved camera's train
  filter wheel live for `Light`/`Flat`; `Dark`/`Bias` always render the
  fixed `"NA"`/`0` regardless of whether a wheel is present, and any
  frame type falls back to the same `"NA"`/`0` when the train has no
  filter wheel at all.

  `{sensor_temp}` renders the sensor temperature in whole degrees
  (`-10C`). A camera with no temperature sensor, whose `CCDTemperature`
  answers `NOT_IMPLEMENTED`, renders the fixed `"NA"`, its document
  carrying no `sensor_temperature_c`, and so does a read that fails or
  does not answer within 3 s: a temperature read never fails the
  capture.

  `light_source` (`panel`/`sky`) says what lit the frame. It tells a
  panel flat from a sky flat, which are both `Flat`; it is accepted on
  a `Flat` and on an untyped capture, recorded on the document verbatim
  and refused as a tool error on a `Light`, `Dark` or `Bias`. What it
  changes while conditions are unsafe is safety.feature's.

  See docs/services/rp.md § Capture Tool Details and
  docs/crates/rp-targets.md § File-naming template for the full
  contract.

  Background:
    Given a running Alpaca simulator

  Scenario: frame_type is omitted and capture keeps writing a flat filename
    Given rp is running with a capture rig and naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 100 ms
    Then the tool call should succeed
    And the captured image_path should be a flat uuid8-named .fits file

  Scenario: frame_type without a configured naming pattern still stamps the document
    Given rp is running with a capture rig and no naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 1000 ms and frame_type "Dark"
    And I fetch the document for the captured document_id
    Then the tool call should succeed
    And the captured image_path should be a flat uuid8-named .fits file
    And the document field "frame_type" should be "Dark"
    And the document's target slug should be "dark"
    And the document body should not contain "light_source"

  Scenario: A Light frame with no target is refused before the exposure starts
    Given a test webhook receiver subscribed to "exposure_started"
    And rp is running with a capture rig and naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 1000 ms and frame_type "Light"
    Then the tool call should return an error
    And the error message should contain "capture: frame_type Light requires target"
    And no "exposure_started" event arrives within 500 ms

  Scenario Outline: A Light frame whose target is <case> is refused before the exposure starts
    Given a test webhook receiver subscribed to "exposure_started"
    And rp is running with a capture rig and naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 1000 ms, target "<target>", and frame_type "Light"
    Then the tool call should return an error
    And the error message should contain "<message>"
    And no "exposure_started" event arrives within 500 ms

    Examples:
      | case    | target         | message                                    |
      | unknown | does-not-exist | capture: unknown target 'does-not-exist'   |
      | invalid | m_33           | capture: invalid target slug 'm_33'        |

  Scenario: A Light frame with a known target renders a templated path and denormalizes the document target
    Given rp is running with a capture rig and naming templates configured
    And the MCP client has added a target named "M33" at ra_hours 1.4642 dec_degrees 30.6602
    When the MCP client calls "capture" with camera "main-cam" for 1000 ms, the added target, and frame_type "Light"
    And I fetch the document for the captured document_id
    Then the tool call should succeed
    And the captured image_path should exist on disk
    And the captured image_path should contain "/Light/"
    And the captured image_path should end in the document's uuid8 suffix
    And the document field "frame_type" should be "Light"
    And the document's target slug should be "m33"
    And the document's target display_name should be "M33"

  Scenario: A Dark frame with no target uses the reserved "dark" slug
    Given rp is running with a capture rig and naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 1000 ms and frame_type "Dark"
    And I fetch the document for the captured document_id
    Then the tool call should succeed
    And the captured image_path should contain "/dark/"
    And the captured image_path should contain "/Dark/"
    And the document field "frame_type" should be "Dark"
    And the document's target slug should be "dark"
    And the document's target display_name should be absent

  Scenario: A Dark frame always renders "NA" for filter, even with a filter wheel present
    Given rp is running with a capture rig and naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 1000 ms and frame_type "Dark"
    Then the tool call should succeed
    And the captured image_path should contain "_NA_"

  Scenario: A camera with no filter wheel renders "NA" for a Light frame's filter
    Given rp is running with a filter-wheel-less capture rig and naming templates configured
    And the MCP client has added a target named "M33" at ra_hours 1.4642 dec_degrees 30.6602
    When the MCP client calls "capture" with camera "main-cam" for 1000 ms, the added target, and frame_type "Light"
    Then the tool call should succeed
    And the captured image_path should contain "_NA_"

  Scenario: A camera with no temperature sensor renders "NA" for sensor_temp
    Given rp is running with the simulated camera and naming templates configured
    When the MCP client calls "capture" with camera "sim-cam" for 100 ms and frame_type "Dark"
    And I fetch the document for the captured document_id
    Then the tool call should succeed
    And the captured image_path should contain "_fpos_0_NA_"
    And the document body should not contain "sensor_temperature_c"

  Scenario: Two captures in the same sub-spec get incrementing frame numbers
    Given rp is running with a capture rig and naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 1000 ms and frame_type "Dark"
    Then the tool call should succeed
    And the captured image_path should contain "_0001_"
    When the MCP client calls "capture" with camera "main-cam" for 1000 ms and frame_type "Dark"
    Then the tool call should succeed
    And the captured image_path should contain "_0002_"

  Scenario: A panel flat records its light source on the document
    Given rp is running with a capture rig and no naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 100 ms, frame_type "Flat", and light_source "panel"
    And I fetch the document for the captured document_id
    Then the tool call should succeed
    And the document field "frame_type" should be "Flat"
    And the document field "light_source" should be "panel"

  Scenario: An untyped capture records its light source and keeps its flat filename
    Given rp is running with a capture rig and naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 100 ms and light_source "sky"
    And I fetch the document for the captured document_id
    Then the tool call should succeed
    And the captured image_path should be a flat uuid8-named .fits file
    And the document field "light_source" should be "sky"
    And the document body should not contain "frame_type"

  Scenario Outline: A light source is refused on a <frame_type> frame
    Given rp is running with a capture rig and no naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 100 ms, frame_type "<frame_type>", and light_source "panel"
    Then the tool call should return an error
    And the error message should contain "light_source"

    Examples:
      | frame_type |
      | Light      |
      | Dark       |
      | Bias       |
