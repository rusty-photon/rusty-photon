@serial
Feature: A measured light frame records its target's brightest region
  A frame's measurement reports target_highlight beside its stars and its
  background: how bright the brightest region of the frame's target is, the
  largest 5 x 5 median in ADU inside the target's catalogue footprint, and
  how many of the footprint's pixels are at or above the usable well of the
  camera's mode and at the clip level. The stars in the footprint are left
  out, and the clipped ones told by their shape alone are listed beside what
  the record would be with them. It is carried by measure_basic's result, by frame_measured and by the
  image_analysis section of the frame's sidecar, which is the record.

  The footprint is the catalogue object's own disc. It is placed by the
  frame's plate solution, or by its pointing when it has none and the
  object's centre is close enough to the frame's. A frame captured with both
  measure and solve is measured without waiting for the solver, and its
  highlight is taken again under the solution once there is one.

  target_highlight is null, never an estimate, for a frame that is no
  target's light frame or not from a monochrome sensor, for a target with no catalogue object or one of
  unknown size, for a footprint that cannot be placed and for one that lies
  off the frame. The usable-well fields are null while no published camera
  mode applies to the frame.

  The canned solution of these scenarios puts M 31, a disc 177.8 arcminutes
  across, over the whole of an 800 x 600 frame of 1.05 arcseconds a pixel.

  See docs/services/rp.md § The target's highlight.

  Background:
    Given a running Alpaca simulator

  Scenario: A solved light frame of a catalogue object records its brightest region
    Given a stub plate solver returning a canned WCS
    And rp is running with a capture rig and naming templates configured
    And the MCP client has added catalog target "M 31"
    And the operator is subscribed to the event stream
    When the MCP client captures a 100 ms light frame of the added target with solve
    Then the tool call should succeed
    And the event stream delivers the "frame_solved" event
    When the MCP client calls "measure_basic" with the captured document_id
    And I fetch the document for the captured document_id
    Then the document at "/target/catalog_object/name" should be the JSON "M 31"
    And the document at "/target/catalog_object/size_arcmin" should be the JSON 177.8
    And the document at "/sections/image_analysis/target_highlight/object" should be the JSON "M 31"
    And the document at "/sections/image_analysis/target_highlight/placed_by" should be the JSON "plate_solution"
    And the document at "/sections/image_analysis/target_highlight/footprint_pixels" should be the JSON 480000
    And the document at "/sections/image_analysis/target_highlight/footprint_fraction" should be 0.0059 within 0.0001
    And the document at "/sections/image_analysis/target_highlight/peak_adu" should be a number
    And the document at "/sections/image_analysis/target_highlight/clip_level_adu" should be a number
    And the document at "/sections/image_analysis/target_highlight/pixels_at_clip" should be a number
    And the document at "/sections/image_analysis/target_highlight/usable_well_level_adu" should be the JSON null
    And the document at "/sections/image_analysis/target_highlight/pixels_at_usable_well" should be the JSON null

  Scenario: A published camera mode gives the frame its usable-well level
    Given a stub plate solver returning a canned WCS
    And rp's data_directory is pinned to a fresh tempdir
    And rp is running with a capture rig and naming templates configured
    And the MCP client has added catalog target "M 31"
    And the operator is subscribed to the event stream
    When the exposure model fitted at "2026-01-02T10:00:00Z" is published for the simulator's camera
    And the MCP client captures a 100 ms light frame of the added target with solve
    Then the event stream delivers the "frame_solved" event
    When the MCP client calls "measure_basic" with the captured document_id
    And I fetch the document for the captured document_id
    Then the document at "/sections/image_analysis/target_highlight/usable_well_level_adu" should be a number
    And the document at "/sections/image_analysis/target_highlight/pixels_at_usable_well" should be a number

  Scenario: A frame measured before its solve ends has its highlight placed once it is solved
    Given a test webhook receiver subscribed to the events "frame_measured"
    And a stub plate solver returning a canned WCS after 2000 ms
    And rp is running with a capture rig and naming templates configured
    And the MCP client has added catalog target "M 31"
    When the MCP client calls "capture" with camera "main-cam" for 100 ms and the JSON arguments {"target": "m-31", "frame_type": "Light", "solve": true, "measure": {"min_area": 5, "max_area": 500}}
    Then the tool call should succeed
    And the "frame_measured" event should name the captured document
    And the "frame_measured" event payload at "/target_highlight" should be the JSON null
    And the captured document at "/sections/image_analysis/target_highlight/placed_by" becomes the JSON "plate_solution"

  Scenario: A light frame of a target added by its coordinates has no highlight
    Given a stub plate solver returning a canned WCS
    And rp is running with a capture rig and naming templates configured
    And the MCP client has added a target named "Field 1" at ra_hours 0.71232 dec_degrees 41.269
    And the operator is subscribed to the event stream
    When the MCP client captures a 100 ms light frame of the added target with solve
    Then the event stream delivers the "frame_solved" event
    When the MCP client calls "measure_basic" with the captured document_id
    And I fetch the document for the captured document_id
    Then the document should have no value at "/target/catalog_object"
    And the document at "/sections/image_analysis/target_highlight" should be the JSON null

  Scenario: A footprint that lies off the frame gives no highlight
    Given a stub plate solver returning a canned WCS
    And rp is running with a capture rig and naming templates configured
    # The canned solution is of M 31, 67 degrees from M 57.
    And the MCP client has added catalog target "M 57"
    And the operator is subscribed to the event stream
    When the MCP client captures a 100 ms light frame of the added target with solve
    Then the event stream delivers the "frame_solved" event
    When the MCP client calls "measure_basic" with the captured document_id
    And I fetch the document for the captured document_id
    Then the document at "/target/catalog_object/name" should be the JSON "M 57"
    And the document at "/sections/image_analysis/target_highlight" should be the JSON null

  Scenario: A frame that is no target's light frame has no highlight
    Given rp is running with a camera on the simulator
    When the MCP client calls "capture" with camera "main-cam" for 100 ms
    And the MCP client calls "measure_basic" with the captured document_id
    And I fetch the document for the captured document_id
    Then the document at "/sections/image_analysis/target_highlight" should be the JSON null
