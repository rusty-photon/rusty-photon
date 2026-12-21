@serial
Feature: Capture files a mosaic's frames under its panels' slugs
  A mosaic's panel is imaged under its own slug, the mosaic's slug, `--p`
  and the panel's number (rp.md § Mosaics). `capture` takes a panel's
  slug as its `target`: it resolves to the panel's centre and display
  name, and the frame is filed under the panel's slug, so it counts
  toward that panel's progress. The exposure document's `target` records
  the panel's `slug`, `display_name`, `ra_hours` and `dec_degrees`, with
  `mosaic` naming the mosaic's slug and the panel's number.

  A Light capture that names the mosaic's own slug is refused before
  the exposure starts, as an unknown slug is: its frame would belong to
  no panel.

  These scenarios run the capture rig of `capture_target_linkage.feature`
  with its train `main` at a focal length of 530 mm, so rp knows the
  train's field once the camera connects.

  Background:
    Given a running Alpaca simulator

  Scenario: A Light frame of a panel is filed under the panel's slug and counts toward the panel
    Given rp is running with a capture rig of known field and naming templates configured
    And the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    And the MCP client has set its goals to:
      | filter | binning | exposure_duration | desired_count |
      | Red    | 1x1     | 1s                | 5             |
    When the MCP client calls "set_filter" with filter wheel "main-fw" and filter "Red"
    And the MCP client calls "capture" with camera "main-cam" for 1000 ms, target "m31--p2", and frame_type "Light"
    And I fetch the document for the captured document_id
    Then the tool call should succeed
    And the captured image_path should contain "/m31--p2/"
    And the document's target slug should be "m31--p2"
    And the document's target display_name should be "M31 P2"
    And the document's target mosaic should be {"slug": "m31", "panel": 2}
    When the MCP client calls "record_exposure" for target "m31--p2" filter "Red"
    Then the tool call should succeed
    And the reported progress should be exactly:
      | filter | binning | exposure_duration | good | total | desired_count |
      | Red    | 1x1     | 1s                | 1    | 1     | 5             |
    When the MCP client calls "record_exposure" for target "m31--p1" filter "Red"
    Then the reported progress should be exactly:
      | filter | binning | exposure_duration | good | total | desired_count |
      | Red    | 1x1     | 1s                | 0    | 0     | 5             |

  Scenario: A Light frame naming a mosaic's own slug is refused before the exposure starts
    Given a test webhook receiver subscribed to "exposure_started"
    And rp is running with a capture rig of known field and naming templates configured
    And the MCP client has added the target "M31" at ra_hours 0.712 dec_degrees 41.269 with the mosaic {"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}
    When the MCP client calls "capture" with camera "main-cam" for 1000 ms, target "m31", and frame_type "Light"
    Then the tool call should return an error
    And the error message should contain "capture: 'm31' is a mosaic of 2 panels"
    And no "exposure_started" event arrives within 500 ms
