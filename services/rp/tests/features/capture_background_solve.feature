@serial
Feature: Capture solves its light frame once it is written
  `capture` takes an optional `solve`. With it, once the frame is
  written, rp plate-solves it in the camera's solve lane, on a task of
  its own, after the call has answered: no capture and no frame's write
  waits for the solve, so the next exposure starts while the previous
  frame is still being solved.

  The solve is plate_solve's, called with the frame's document_id, so
  it is hinted by the frame's own record and writes the frame's wcs
  section when it solves. It reports on frame_solved, a point event
  carrying the frame's document_id, file_path, train_id, frame_type and
  frame, the solution and offset_arcsec, the great-circle distance from
  the solved centre to the target's catalogue position the document
  records; a frame that does not solve carries those fields null and
  an error. A solution plate_solve refuses for being off the frame's
  pixel scale (plate_solve.feature) is a frame that does not solve, so
  it gives no offset. Either outcome is noted in the frame's
  frame_solve section, and no plate_solve event is emitted for it.

  `solve` is accepted on a Light frame alone, since the offset needs
  the frame's target, and only on a rig with a plate solver configured.
  Both refusals come before the exposure starts, so they cost no
  exposure.

  See docs/services/rp.md § Capture Tool Details, Solving the frame.

  Background:
    Given a running Alpaca simulator

  Scenario: The next exposure starts while the previous light frame is still being solved
    Given a stub plate solver returning a canned WCS after 3000 ms
    And rp is running with a capture rig and naming templates configured
    And the MCP client has added a target named "M31" at ra_hours 0.71232 dec_degrees 41.269
    And the operator is subscribed to the event stream
    When the MCP client captures a 100 ms light frame of the added target with solve
    Then the tool call should succeed
    When the MCP client captures a 100 ms light frame of the added target with solve
    Then the tool call should succeed
    And the event stream delivers the "frame_solved" event
    And the second "exposure_started" comes before the first "frame_solved" on the event stream

  Scenario: A solved light frame reports its offset from the target and keeps it with the frame
    Given a stub plate solver returning a canned WCS
    And rp is running with a capture rig and naming templates configured
    # The canned solution is RA 10.6848 deg, Dec 41.269 deg: 0.01 deg
    # north of this target, which is 36 arcseconds.
    And the MCP client has added a target named "M31" at ra_hours 0.71232 dec_degrees 41.259
    And the operator is subscribed to the event stream
    When the MCP client captures a 100 ms light frame of the added target with solve
    Then the tool call should succeed
    And the event stream delivers the "frame_solved" event
    And the "frame_solved" event names the captured document, the train "main" and the target "m31"
    And the "frame_solved" event's offset_arcsec is 36.0 to within 0.1
    And the "frame_solved" event's rotation_deg is 12.3 to within 0.001
    And the "frame_solved" event carries no error
    And the event stream carries no "plate_solve_started" event
    When I fetch the exposure document for the captured document_id
    Then the exposure document should contain a section named "wcs"
    And the "frame_solve" section's offset_arcsec is 36.0 to within 0.1

  Scenario: A light frame that does not solve is reported and noted with the frame
    Given a stub plate solver returning error code "solve_failed" with message "no stars matched"
    And rp is running with a capture rig and naming templates configured
    And the MCP client has added a target named "M31" at ra_hours 0.71232 dec_degrees 41.269
    And the operator is subscribed to the event stream
    When the MCP client captures a 100 ms light frame of the added target with solve
    Then the tool call should succeed
    And the event stream delivers the "frame_solved" event
    And the "frame_solved" event names the captured document, the train "main" and the target "m31"
    And the "frame_solved" event's error contains "solve_failed"
    And the "frame_solved" event carries no offset_arcsec
    When I fetch the exposure document for the captured document_id
    Then the exposure document should not contain a section named "wcs"
    And the "frame_solve" section's error contains "solve_failed"

  # 5.6 um pixels at 530 mm are 2.1794 arcseconds per pixel, and 2.29
  # is 5 % more.
  Scenario: A light frame whose solution is off its pixel scale reports no offset
    Given a stub plate solver returning a solution at 2.29 arcseconds per pixel
    And rp is running with a capture rig of focal length 530 mm and naming templates configured
    And the MCP client has added a target named "M31" at ra_hours 0.71232 dec_degrees 41.259
    And the operator is subscribed to the event stream
    When the MCP client captures a 100 ms light frame of the added target with solve
    Then the tool call should succeed
    And the event stream delivers the "frame_solved" event
    And the "frame_solved" event's error contains "solve_failed"
    And the "frame_solved" event's error contains "focal_length_mm (530)"
    And the "frame_solved" event carries no offset_arcsec
    When I fetch the exposure document for the captured document_id
    Then the exposure document should not contain a section named "wcs"
    And the "frame_solve" section's error contains "solve_failed"

  Scenario Outline: solve on a <frame_type> frame is refused before the exposure starts
    Given a test webhook receiver subscribed to "exposure_started"
    And a stub plate solver returning a canned WCS
    And rp is running with a capture rig and naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 100 ms, frame_type "<frame_type>", and solve
    Then the tool call should return an error
    And the error message should contain "capture: solve applies to a Light frame"
    And no "exposure_started" event arrives within 500 ms

    Examples:
      | frame_type |
      | Dark       |
      | Flat       |
      | Bias       |

  Scenario: solve on an untyped capture is refused before the exposure starts
    Given a test webhook receiver subscribed to "exposure_started"
    And a stub plate solver returning a canned WCS
    And rp is running with a capture rig and naming templates configured
    When the MCP client calls "capture" with camera "main-cam" for 100 ms and solve
    Then the tool call should return an error
    And the error message should contain "capture: solve applies to a Light frame"
    And no "exposure_started" event arrives within 500 ms

  Scenario: solve on a rig with no plate solver is refused before the exposure starts
    Given a test webhook receiver subscribed to "exposure_started"
    And rp is running with a capture rig and naming templates configured
    And the MCP client has added a target named "M31" at ra_hours 0.71232 dec_degrees 41.269
    When the MCP client captures a 100 ms light frame of the added target with solve
    Then the tool call should return an error
    And the error message should contain "capture: solve needs a plate solver, and none is configured"
    And no "exposure_started" event arrives within 500 ms
