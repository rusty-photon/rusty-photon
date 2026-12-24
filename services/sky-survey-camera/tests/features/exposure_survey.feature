@serial
Feature: StartExposure survey-fetch path
  StartExposure derives a cutout from the optics and pointing, fetches
  it from the survey backend (or serves it from cache), and exposes it
  as ImageArray, top row first as a camera's is: the cutout's FITS
  stores its rows bottom-up, so its first stored row, the southern
  edge, is the frame's last row. Light=false skips the survey fetch and
  yields a zero frame. A colour survey, which hips2fits serves and
  SkyView does not, gives a frame of three planes, red, green and blue;
  a cutout whose planes disagree with the configured survey.color fails
  the exposure. Backend errors propagate as ASCOM
  UNSPECIFIED_ERROR and do not poison the cache.

  Scenario: The cutout's first stored row is the frame's bottom row
    Given the camera is connected with the survey backend stubbed
    And the survey backend returns a FITS cutout whose first stored row reads 7
    When I StartExposure with default parameters
    Then every pixel of the resulting image's row 479 reads 7
    And every pixel of the resulting image's row 0 reads 0

  Scenario: Healthy survey response yields an image of the requested dimensions
    Given the camera is connected with the survey backend stubbed
    And the survey backend returns a healthy FITS cutout
    When I StartExposure with default parameters
    Then the resulting image has dimensions 640 by 480

  Scenario: Light equals false yields a zero frame and no outbound request
    Given the camera is connected with the survey backend stubbed
    And the survey backend returns a healthy FITS cutout
    When I StartExposure with Light=false
    Then the resulting image has dimensions 640 by 480
    And every pixel of the resulting image is zero
    And no outbound survey HTTP request was made

  Scenario: Cache hit serves the image without an outbound request
    Given the camera is connected with the survey backend stubbed
    And the cache contains a hit for the next request
    When I StartExposure with default parameters
    Then the resulting image has dimensions 640 by 480
    And no outbound survey HTTP request was made

  Scenario: Survey HTTP 500 surfaces ASCOM UNSPECIFIED_ERROR
    Given the camera is connected with the survey backend stubbed
    And the survey backend returns HTTP 500
    When I StartExposure with default parameters
    Then the exposure fails with ASCOM UNSPECIFIED_ERROR

  Scenario: Survey timeout surfaces ASCOM UNSPECIFIED_ERROR
    Given the camera is connected with the survey backend stubbed
    And the survey backend exceeds the request timeout
    When I StartExposure with default parameters
    Then the exposure fails with ASCOM UNSPECIFIED_ERROR

  Scenario: Malformed FITS body surfaces ASCOM UNSPECIFIED_ERROR
    Given the camera is connected with the survey backend stubbed
    And the survey backend returns a malformed FITS body
    When I StartExposure with default parameters
    Then the exposure fails with ASCOM UNSPECIFIED_ERROR

  Scenario: hips2fits is asked for the pointing's cutout on the sensor's pixel grid
    Given the survey is "CDS/P/DSS2/red" from hips2fits
    And the initial pointing is RA 83.8221 Dec -5.3911
    And the camera is connected with the survey backend stubbed
    And the survey backend returns a healthy FITS cutout
    When I StartExposure with default parameters
    Then the resulting image has dimensions 640 by 480
    And hips2fits was asked for "CDS/P/DSS2/red" as 640 by 480 pixels centred on RA 83.8221 Dec -5.3911

  Scenario: A colour survey yields a frame of red, green and blue
    Given the survey is the colour survey "CDS/P/DSS2/color" from hips2fits
    And the camera is connected with the survey backend stubbed
    And the survey backend returns a colour FITS cutout of red 200, green 100 and blue 50
    When I StartExposure with default parameters
    Then the resulting image has dimensions 640 by 480
    And every pixel of the resulting image reads red 200, green 100 and blue 50

  Scenario: A colour survey's dark frame has three planes too
    Given the survey is the colour survey "CDS/P/DSS2/color" from hips2fits
    And the camera is connected with the survey backend stubbed
    When I StartExposure with Light=false
    Then the resulting image has dimensions 640 by 480
    And every pixel of the resulting image reads red 0, green 0 and blue 0
    And no outbound survey HTTP request was made

  Scenario: A black and white cutout of a survey configured as colour fails the exposure
    Given the survey is the colour survey "CDS/P/DSS2/red" from hips2fits
    And the camera is connected with the survey backend stubbed
    And the survey backend returns a healthy FITS cutout
    When I StartExposure with default parameters
    Then the exposure fails with ASCOM UNSPECIFIED_ERROR
    And the exposure's error names "survey.color"
    And nothing is cached

  Scenario: A colour cutout of a survey configured as black and white fails the exposure
    Given the survey is "CDS/P/DSS2/color" from hips2fits
    And the camera is connected with the survey backend stubbed
    And the survey backend returns a colour FITS cutout of red 200, green 100 and blue 50
    When I StartExposure with default parameters
    Then the exposure fails with ASCOM UNSPECIFIED_ERROR
    And the exposure's error names "survey.color"
    And nothing is cached

  Scenario: The reason hips2fits refuses a request reaches the client
    Given the survey is "CDS/P/NOPE" from hips2fits
    And the camera is connected with the survey backend stubbed
    And the survey backend refuses the request because "Could not find a HiPS matching CDS/P/NOPE"
    When I StartExposure with default parameters
    Then the exposure fails with ASCOM UNSPECIFIED_ERROR
    And the exposure's error names "Could not find a HiPS matching CDS/P/NOPE"
