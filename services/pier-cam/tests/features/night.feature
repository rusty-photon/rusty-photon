@serial
Feature: The night
  pier-cam records between dusk and dawn. Each is an end of the civil
  twilight that rp's get_twilight gives for the night's date with kind
  "civil", begin_utc in the evening and end_utc in the morning, moved by
  night.dusk_offset and night.dawn_offset. The night is named by the date
  it was asked for, and that name is its directory under data_dir. The
  window, with the offsets applied, is written to night.json in that
  directory, so a restart in the middle of the night knows its dawn
  without rp.

  GET /api/status reports the state. It is "day" outside the window and
  "no_window" while rp has not given the night's window; neither takes an
  exposure. It is "recording" while it is night and the camera reads
  connected: a frame starts every capture.interval, written to frames/ in
  the night's directory with a line of frames.jsonl beside it, and
  GET /api/latest.jpg answers the latest as a JPEG with
  Cache-Control "no-cache", and 404 before the first. After the night's
  dawn the loop stops and the night's frames are made into
  <night>.mp4 in the night's directory.

  rp unreachable is tried again, backing off from 1 s to 30 s; a tool
  error, such as rp having no site, is logged at WARN once and tried again
  every hour.

  Scenario: At a site in the day, the state is day and no exposure is taken
    Given rp is running at a site whose dawn has passed
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam's state becomes "day"
    And OmniSim's camera starts no exposure for 10 seconds
    And GET "/api/latest.jpg" answers 404

  @wip
  Scenario: At a site in the night, frames appear and the latest frame answers as a JPEG
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam's state becomes "recording"
    And pier-cam has taken at least 2 frames tonight
    And GET "/api/latest.jpg" answers 200 with the header "Content-Type" of "image/jpeg"
    And GET "/api/latest.jpg" answers 200 with the header "Cache-Control" of "no-cache"
    And the night's directory holds a JPEG under "frames/" and a line of "frames.jsonl" for each frame taken

  Scenario: The night's window is written to its directory with the offsets applied
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    When pier-cam is started with a dusk_offset of "-30m" and a dawn_offset of "15m"
    Then pier-cam's state becomes "recording"
    And night.json in the night's directory holds the night, dusk and dawn GET /api/status reports
    And the night's dusk is its civil twilight's begin_utc moved by -30 minutes
    And the night's dawn is its civil twilight's end_utc moved by 15 minutes

  @wip
  Scenario: A dawn seconds away stops the loop and makes the night's video
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s", an exposure_max of "1s" and its dawn 20 seconds away
    Then pier-cam has taken at least 2 frames tonight
    And pier-cam's state becomes "day"
    And the night's video is made
    And OmniSim's camera starts no exposure for 10 seconds

  Scenario: While rp does not answer and no window is kept, the state is no_window and no exposure is taken
    Given rp does not answer
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam's state becomes "no_window"
    And OmniSim's camera starts no exposure for 10 seconds

  Scenario: An rp with no site leaves the state no_window and its tool error is logged at WARN once
    Given rp is running with no site
    And OmniSim's camera is connected
    When pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    Then pier-cam's state becomes "no_window"
    And pier-cam logs 1 WARN line naming "get_twilight" in 10 seconds

  Scenario: A night whose window its directory holds goes on recording through an rp outage
    Given rp is running at a site whose dusk has passed
    And OmniSim's camera is connected
    And pier-cam is started with a capture interval of "2s" and an exposure_max of "1s"
    And pier-cam's state becomes "recording"
    When rp stops
    And pier-cam restarts
    Then pier-cam's state becomes "recording"
    And pier-cam takes at least 2 more frames tonight
