@serial
Feature: The night
  pier-cam records between dusk and dawn: the sunset at the configured
  site and the sunrise after it, moved by night.dusk_offset and
  night.dawn_offset. The night is named by the date its sunset is computed
  for, and that name is its directory under data_dir. The window, with the
  offsets applied, is written to night.json in that directory.

  GET /api/status reports the state. It is "day" outside the window, when
  no exposure is taken. It is "recording" while it is night and the camera
  reads connected: a frame starts every capture.interval, written to
  frames/ in the night's directory with a line of frames.jsonl beside it,
  and GET /api/latest.jpg answers the latest as a JPEG with
  Cache-Control "no-cache", and 404 before the first. After the night's
  dawn the loop stops and the night's frames are made into
  <night>.mp4 in the night's directory.

  Scenario: At a site in the day, the state is day and no exposure is taken
    Given pier-cam's site is in the morning
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam's state becomes "day"
    And OmniSim's camera reads Connected false
    And OmniSim's camera stays disconnected for 10 seconds
    And GET "/api/latest.jpg" answers 404

  Scenario: At a site in the night, frames appear and the latest frame answers as a JPEG
    Given pier-cam's site is in the night
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam's state becomes "recording"
    And pier-cam has taken at least 2 frames tonight
    And GET "/api/latest.jpg" answers 200 with the header "Content-Type" of "image/jpeg"
    And GET "/api/latest.jpg" answers 200 with the header "Cache-Control" of "no-cache"
    And the night's directory holds a JPEG under "frames/" and a line of "frames.jsonl" for each frame taken

  Scenario: The night's window is written to its directory with the offsets applied
    Given pier-cam's site is in the night
    And OmniSim's camera is connected
    When pier-cam is started with a dusk_offset of "-30m" and a dawn_offset of "15m"
    Then pier-cam's state becomes "recording"
    And night.json in the night's directory holds the night, dusk and dawn GET /api/status reports
    And the night's dusk is its sunset moved by -30 minutes
    And the night's dawn is its sunrise moved by 15 minutes

  Scenario: A dawn seconds away stops the loop and makes the night's video
    Given pier-cam's site is in the night
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s", an exposure_max of "1s" and its dawn 20 seconds away
    Then pier-cam has taken at least 2 frames tonight
    And pier-cam's state becomes "day"
    And the night's video is made
    And OmniSim's camera reads Connected false
    And OmniSim's camera stays disconnected for 10 seconds

  Scenario: A restart in the night goes on recording it
    Given pier-cam's site is in the night
    And OmniSim's camera is connected
    And pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    And pier-cam's state becomes "recording"
    When pier-cam restarts
    Then pier-cam's state becomes "recording"
    And pier-cam takes at least 2 more frames tonight
