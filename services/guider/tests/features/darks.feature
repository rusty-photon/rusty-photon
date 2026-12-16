Feature: The dark library
  The guider keeps a library of master darks, one for each exposure, in
  `darks/` in its state directory (docs/services/guider.md § Darks). A
  client stores a master with `PUT /api/v1/darks/{exposure}`: a multipart
  body of the master's record as JSON and its pixels as Alpaca ImageBytes.
  The guider maps the master's defects as it receives it, each pixel that
  stands above the dark around it by more than three times the larger of
  the darks' noise and the master's scatter, and answers with the record
  as stored and the number of its defects. A new master of an exposure
  replaces the old one, and the library outlasts a restart.

  A master is refused with `invalid_request` when its body does not have
  the shape the API takes: an exposure other than the path's, fewer than 3
  frames, a `noise_adu` that is not a positive number, or pixels whose
  dimensions are not the camera's at the binning. It is refused with
  `dark_rejected` when it was taken with another camera than the guider's,
  and when its map holds more than `darks.max_defect_fraction` of the
  frame's pixels, 5 % unless configured. The library then keeps what it
  held. `GET /api/v1/darks` lists the masters, with
  what a master must be taken at to serve the guider's frames and the
  master in use; `GET /api/v1/darks/{exposure}` answers one master with
  its defects, each `[x, y]`, or `no_dark`; `POST /api/v1/darks/clear`
  empties the library.

  When the guider leaves `idle` it reads the camera's `Gain`, `Offset`
  and `ReadoutMode`. A master serves the loop when its exposure is
  `camera.exposure`, and its UniqueID, sensor size and type, binning,
  gain, offset and readout mode are the camera's then. The loop keeps the
  master it started with until it ends, and `stats` reports it as `dark`.

  The simulated devices of each scenario are a 320 × 240 monochrome camera
  with 12 hot pixels, which keeps a gain and an offset and implements no
  `ReadoutMode`, under a sky of three stars, and a mount. The guider polls
  them every 100 ms and exposes for 200 ms at binning 1. A scenario makes
  its master as the guide-darks provider does: the mean of 5 frames of the
  simulated camera covered, with the noise of one of them from frame to
  frame, recorded with the camera's UniqueID, gain and offset.

  Background:
    Given the simulated camera and mount, both connected
    And the simulated camera has 12 hot pixels
    And the simulated sky holds 3 stars
    And a guider configuration naming both devices and a focal length of 206.265 mm

  Scenario: A library that holds no master lists none, with the settings a master must be taken at
    Given the guider is started and has read its camera
    When a client asks for the dark library
    Then the request answers 200 with the body {"frame_settings": {"exposure": "200ms", "binning": 1, "gain": null, "offset": null}, "in_use": null, "darks": []}

  Scenario: The settings a master must be taken at include the configured gain and offset
    Given the guider configuration's "/camera/gain" is the JSON 30
    And the guider configuration's "/camera/offset" is the JSON 10
    And the guider is started and has read its camera
    When a client asks for the dark library
    Then the dark library's frame settings are {"exposure": "200ms", "binning": 1, "gain": 30, "offset": 10}

  Scenario: A master is stored with each hot pixel of the camera among its defects
    Given the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera
    When a client sends the guider the master dark
    Then the request answers 200 with the state "idle" and the master dark as stored
    And the guider's master dark of "200ms" holds each hot pixel of the simulated camera among its defects
    And the dark library lists the master dark of "200ms" alone

  Scenario: A master of a guide camera's size, several megabytes, is stored
    Given the guider is started and has read its camera
    And a master dark of 200 ms for a sensor of 1000 × 800 pixels, flat but for one hot pixel
    When a client sends the guider the master dark
    Then the request answers 200 with the state "idle" and the master dark as stored
    And the dark library lists the master dark of "200ms" alone

  Scenario: A new master of an exposure replaces the old one
    Given the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera
    And a client sends the guider the master dark
    When a client sends the guider the master dark with its record's "/made_at" set to the JSON "2026-12-03T04:05:06Z"
    Then the request answers 200 with the state "idle" and the master dark as stored
    And the dark library lists the master dark of "200ms" alone

  Scenario: The library outlasts a restart
    Given the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera
    And a client sends the guider the master dark
    When the guider is started again
    Then the dark library lists the master dark of "200ms" alone
    And the guider's master dark of "200ms" holds each hot pixel of the simulated camera among its defects

  Scenario: A master file the guider cannot read is set aside, and the library goes on without it
    Given the state directory's darks holds a file 200ms.dark of "not a master"
    And the guider is started and has read its camera
    When a client asks for the dark library
    Then the dark library lists no master dark
    And the state directory's darks holds a file set aside from 200ms.dark

  Scenario: A loop takes the master of its exposure from its frames
    Given the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera
    And a client sends the guider the master dark
    When a client asks the guider to loop
    Then the guider's stats report the master dark of "200ms" in use
    And the dark library reports the master dark of "200ms" in use

  Scenario: A master of another exposure does not serve the loop
    Given the guider is started and has read its camera
    And a master dark of 400 ms made from 5 frames of the covered camera
    And a client sends the guider the master dark
    When a client asks the guider to loop
    Then the guider's stats report no master dark in use
    And the dark library reports no master dark in use

  Scenario: A master taken at another gain does not serve the loop
    Given the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera
    And a client sends the guider the master dark with its record's "/camera/gain" set to the JSON 500
    When a client asks the guider to loop
    Then the guider's stats report no master dark in use

  Scenario: A master taken at the configured gain and offset serves the loop that writes them
    Given the guider configuration's "/camera/gain" is the JSON 30
    And the guider configuration's "/camera/offset" is the JSON 10
    And the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera at gain 30 and offset 10
    And a client sends the guider the master dark
    When a client asks the guider to loop
    Then the guider's stats report the master dark of "200ms" in use

  Scenario: A master sent while the guider loops serves from the next loop
    Given the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera
    And the guider is looping
    When a client sends the guider the master dark
    Then the request answers 200 with the state "looping" and the master dark as stored
    And the guider's stats report no master dark in use
    When a client asks the guider to stop
    And a client asks the guider to loop
    Then the guider's stats report the master dark of "200ms" in use

  Scenario: Clearing empties the library
    Given the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera
    And a client sends the guider the master dark
    When a client asks the guider to clear the dark library
    Then the request answers 200 with the body {"state": "idle"}
    And the dark library lists no master dark
    And the state directory's darks holds no master dark

  Scenario: A master the library does not hold answers no_dark
    Given the guider is started and has read its camera
    When a client asks for the guider's master dark of "2s"
    Then the request answers 404 with the error "no_dark"

  Scenario Outline: A record that does not have the shape the API takes is refused
    Given the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera
    When a client sends the guider the master dark with its record's "<field>" set to the JSON <value>
    Then the request answers 400 with the error "invalid_request"
    And the dark library lists no master dark

    Examples:
      | field               | value       |
      | /exposure           | "1s"        |
      | /frames             | 2           |
      | /noise_adu          | 0           |
      | /noise_adu          | -1.5        |
      | /made_at            | "yesterday" |
      | /camera/sensor_type | "color"     |
      | /camera/width       | 330         |

  Scenario: A master sent to another exposure's path is refused
    Given the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera
    When a client sends the guider the master dark at the path of the exposure "1s"
    Then the request answers 400 with the error "invalid_request"
    And the dark library lists no master dark

  Scenario: A master of another camera is refused, and the library keeps what it held
    Given the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera
    And a client sends the guider the master dark
    When a client sends the guider the master dark with its record's "/camera/unique_id" set to the JSON "another-camera"
    Then the request answers 422 with the error "dark_rejected"
    And the dark library lists the master dark of "200ms" alone

  Scenario: A master whose map holds 2 % of the frame's pixels is stored under the default limit
    Given the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera, every 50th pixel of it 1000 ADU up
    When a client sends the guider the master dark
    Then the request answers 200 with the state "idle" and the master dark as stored
    And the dark library lists the master dark of "200ms" alone

  Scenario: A master whose map holds more than 5 % of the frame's pixels is refused
    Given the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera, every 12th pixel of it 1000 ADU up
    When a client sends the guider the master dark
    Then the request answers 422 with the error "dark_rejected"
    And the refusal's message names "darks.max_defect_fraction (0.05)"
    And the dark library lists no master dark

  Scenario: A configured darks.max_defect_fraction refuses a master whose map holds more
    Given the guider configuration's "/darks/max_defect_fraction" is the JSON 0.01
    And the guider is started and has read its camera
    And a master dark of 200 ms made from 5 frames of the covered camera, every 50th pixel of it 1000 ADU up
    When a client sends the guider the master dark
    Then the request answers 422 with the error "dark_rejected"
    And the refusal's message names "darks.max_defect_fraction (0.01)"
    And the dark library lists no master dark
