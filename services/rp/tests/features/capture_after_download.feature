@serial
Feature: A capture can answer at its download and have its frame measured
  `capture` takes an optional `answer_at`. `persisted`, the default,
  answers once the frame's FITS file and sidecar are written.
  `downloaded` answers as soon as the frame is downloaded, with the same
  `image_path` and `document_id`, and the frame is written after the
  call has answered, so a caller that takes its frames one after
  another starts its next exposure while the previous frame is written.
  A lookup of a frame being written waits for its write to end, and the
  progress scan and `{frame_number}` count it from the answer.

  `capture` also takes an optional `measure`: the inputs of
  `measure_basic` other than the frame, `min_area` and `max_area`
  required and `threshold_sigma` optional, checked before the camera is
  claimed. Once the frame is written, rp measures it as `measure_basic`
  does, records the result as the frame's `image_analysis` section, and
  emits `frame_measured`: the frame's `document_id`, `file_path`,
  `train_id` and `frame_type`, the result's fields, and `frame`, what
  the frame was taken as — its target, filter, binning and exposure as
  the document records them, and the position of the train's terminal
  focuser when the frame was ready.

  The rest is pinned by rp's unit tests, since none of it can be
  arranged against the simulator: a frame being written counted by the
  progress scan and `{frame_number}`, a capture waiting to answer until
  its camera's previous write has ended, a failed write after a
  download answer reported on `exposure_failed` and failing the camera's
  next capture, and a frame written while its camera measures another
  left unmeasured.

  See docs/services/rp.md § Capture Tool Details, Answering at download
  and Measuring the frame.

  Background:
    Given a running Alpaca simulator

  Scenario: A capture that answers at download returns a frame its lookup finds
    Given rp is running with a camera on the simulator
    When the MCP client calls "capture" with camera "main-cam" for 100 ms and the JSON arguments {"answer_at": "downloaded"}
    And I fetch the document for the captured document_id
    Then the tool call should succeed
    And the document field "binning" should be "1x1"
    And the captured frame should be 800 by 600 pixels

  Scenario: A measured frame's frame_measured names the frame and what it was taken as
    Given a test webhook receiver subscribed to the events "frame_measured"
    And rp is running with the whole rig on the simulator
    When the MCP client calls "move_focuser" with focuser "main-focuser" to position 25200
    And the MCP client calls "capture" with camera "main-cam" for 100 ms and the JSON arguments {"measure": {"min_area": 5, "max_area": 500}}
    Then the tool call should succeed
    And the "frame_measured" event should name the captured document
    And the "frame_measured" event payload field "train_id" should be "main"
    And the "frame_measured" event payload at "/frame_type" should be the JSON null
    And the "frame_measured" event payload at "/frame/target" should be the JSON null
    And the "frame_measured" event payload at "/frame/binning" should be the JSON "1x1"
    And the "frame_measured" event payload at "/frame/duration" should be the JSON "100ms"
    And the "frame_measured" event payload at "/frame/focuser_position" should be the JSON 25200
    And the "frame_measured" event payload at "/error" should be the JSON null

  Scenario: A measured frame records its measurement as its image_analysis section
    Given a test webhook receiver subscribed to the events "frame_measured"
    And rp is running with a camera on the simulator
    When the MCP client calls "capture" with camera "main-cam" for 100 ms and the JSON arguments {"answer_at": "downloaded", "measure": {"min_area": 5, "max_area": 500}}
    Then the tool call should succeed
    And the "frame_measured" event should name the captured document
    When I fetch the document for the captured document_id
    Then the document at "/sections/image_analysis/pixel_count" should be the JSON 480000

  Scenario: A measure without max_area is refused before the exposure starts
    Given a test webhook receiver subscribed to "exposure_started"
    And rp is running with a camera on the simulator
    When the MCP client calls "capture" with camera "main-cam" for 100 ms and the JSON arguments {"measure": {"min_area": 5}}
    Then the tool call should return an error
    And no "exposure_started" event arrives within 500 ms
