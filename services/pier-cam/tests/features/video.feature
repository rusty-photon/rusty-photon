@serial
Feature: The night's video
  After the night's dawn the loop stops, an exposure in flight is aborted,
  and every frame of the night's frames/ in time order becomes
  <night>.mp4 in the night's directory: H.264, 4:2:0 BT.709, at video.fps
  frames a second, fast-start, with its moov box ahead of its mdat box so
  that a browser plays it before it has downloaded. It is written to a
  temporary file and renamed into place, so a partial video is never
  served. A night with fewer than two frames has no video and is marked
  done in video.json in its directory, with the reason, so no start takes
  it up again. A start that finds a past night with frames, no video and
  no such mark makes its video.

  Scenario: The night's video holds one sample per frame, its moov box ahead of its mdat box
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s", an exposure_max of "1s" and its dawn 20 seconds away
    Then the night's video is made
    And the night's video holds one sample for each JPEG under "frames/" in the night's directory
    And the night's video has its "moov" box ahead of its "mdat" box
    And the night's video plays at 30 frames a second

  # The samples are read back by rusty_h264's own decoder, which the same
  # crate family's encoder wrote: the step says what that does and does not
  # show.
  Scenario: The night's video decodes frame for frame
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s", an exposure_max of "1s" and its dawn 20 seconds away
    Then the night's video is made
    And every sample of the night's video decodes to a frame of the camera's full frame, its odd last column or row dropped

  Scenario: A night with fewer than two frames has no video and is marked done with the reason
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "30s", an exposure_max of "1s" and its dawn 10 seconds away
    Then pier-cam's state becomes "day"
    And the night's directory holds video.json with a "reason"
    And the night's directory holds no video

  Scenario: A start that finds a past night with frames and no video makes it
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    And pier-cam is started with a capture interval of "2s", an exposure_max of "1s" and its dawn 30 seconds away
    And pier-cam has taken at least 2 frames tonight
    When pier-cam is stopped until its dawn has passed
    And pier-cam is started again
    Then the night's video is made
    And the night's video holds one sample for each JPEG under "frames/" in the night's directory
