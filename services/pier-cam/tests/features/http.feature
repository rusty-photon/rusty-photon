@wip @serial
Feature: The HTTP API
  GET /api/status answers the state, the night, its dusk and dawn, the
  camera's connection and UniqueID, the exposure and gain, the last frame
  (its time, mean and file, or null before the first), the frames taken
  tonight, and the night whose video is being made (or null).
  GET /api/nights lists every night kept, newest first, each with its
  night, its frames, whether it has a video and the video's bytes.
  GET /api/nights/NIGHT/frames lists a night's frames in time order, each
  with its file, time, exposure_s, gain and mean; each frame answers under
  /api/nights/NIGHT/frames/FILE and its preview, 640 pixels wide, under
  /api/nights/NIGHT/previews/FILE. GET /api/nights/NIGHT/video answers the
  night's MP4, answering a Range request with 206 and the bytes asked for
  so that a player can seek, and 404 before it is made. A NIGHT that is
  not a kept night, and a FILE that is not one of its frames, answer 404:
  neither is ever joined to a path unchecked. GET / answers the page.

  Scenario: GET /api/status answers every field of its contract
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam has taken at least 1 frame tonight
    And GET /api/status answers these fields:
      | field            |
      | state            |
      | night            |
      | dusk             |
      | dawn             |
      | camera.connected |
      | camera.unique_id |
      | exposure_s       |
      | gain             |
      | last_frame.time  |
      | last_frame.mean  |
      | last_frame.file  |
      | frames_tonight   |
      | encoding         |

  Scenario: GET /api/nights lists the night in progress first, without a video
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam has taken at least 2 frames tonight
    And GET /api/nights lists tonight first, with its frames counted and "video" false

  Scenario: The night's frames are listed in time order, and each frame and its preview answer as a JPEG
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam has taken at least 2 frames tonight
    And tonight's frames list holds at least 2 frames in time order, each with "file", "time", "exposure_s", "gain" and "mean"
    And each listed frame answers 200 under "frames" with the header "Content-Type" of "image/jpeg"
    And each listed frame answers 200 under "previews" with a JPEG 640 pixels wide

  Scenario: The night's video answers a Range request with 206 and the bytes asked for
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s", an exposure_max of "1s" and its dawn 20 seconds away
    Then the night's video is made
    And a GET of the night's video answers 200 with the header "Content-Type" of "video/mp4"
    And a GET of the night's video answers 200 with the header "Accept-Ranges" of "bytes"
    And a GET of the night's video with the header "Range" of "bytes=0-99" answers 206 with the first 100 bytes of the file
    And that answer's "Content-Range" is "bytes 0-99/" and the file's length

  Scenario: The night's video answers 404 before it is made
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam has taken at least 1 frame tonight
    And a GET of the night's video answers 404

  Scenario Outline: A night that is not kept answers 404
    Given rp does not answer
    And the camera's server does not answer
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then GET "<path>" answers 404

    Examples:
      | path                                                  |
      | /api/nights/1999-01-01/frames                         |
      | /api/nights/1999-01-01/video                          |
      | /api/nights/1999-01-01/frames/19990101T000000Z.jpg    |
      | /api/nights/1999-01-01/previews/19990101T000000Z.jpg  |
      | /api/nights/not-a-night/frames                        |
      | /api/nights/..%2F..%2Fetc/frames                      |

  Scenario Outline: A file that is not one of the night's frames answers 404
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    And pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    And pier-cam has taken at least 1 frame tonight
    Then GET "<route>" of tonight answers 404

    Examples:
      | route                        |
      | frames/19990101T000000Z.jpg  |
      | frames/night.json            |
      | frames/..%2Fnight.json       |
      | frames/..%2F..%2Fstate.json  |
      | previews/..%2Fframes.jsonl   |

  Scenario: GET / answers the page
    Given rp does not answer
    And the camera's server does not answer
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then GET "/" answers 200 with the header "Content-Type" of "text/html; charset=utf-8"
