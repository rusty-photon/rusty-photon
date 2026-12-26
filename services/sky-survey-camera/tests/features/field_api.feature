@serial
Feature: The field of the next exposures
  POST /sky-survey/field asks the next light exposures for another field
  than the optics' own, at the sensor's pixel count: fov_x_deg is the
  field along the sensor's width, in degrees, its height keeping the
  optics' proportions, and null is the optics' own. The next exposure
  asks the survey backend for a cutout of that field, and GET
  /sky-survey/optics reports the field in effect and the plate scales it
  gives. fov_x_deg is required; a number must be in (0, 180], as must
  the height it gives, and anything else is refused with 400, the field
  unchanged. The field belongs to the session: POST while disconnected
  returns 409, and a disconnect, like the start of a connect, returns
  the field to the optics' own. An exposure takes the field in effect at
  its start, so a field asked for while one is in flight is the next
  exposure's.

  The camera these scenarios start has optics of 1000 mm and 3.76 µm
  pixels on a sensor of 640 by 480: 0.7756 arcseconds a pixel, a field
  of 0.1379 by 0.1034 degrees.

  Scenario Outline: A field asked for is the size of the next cutout, from either backend, and the optics report it
    Given the survey is "<survey>" from <backend>
    And the camera is connected with the survey backend stubbed
    And the survey backend returns a healthy FITS cutout
    When I POST a field of 0.5 degrees to the field endpoint
    Then the position response status is 204
    When I GET the optics endpoint
    Then the optics response reports a field of 0.5 by 0.375 degrees over 640 by 480 pixels
    And the optics response reports a plate scale of 2.8125 by 2.8125 arcseconds per pixel
    When I StartExposure with default parameters
    Then the resulting image has dimensions 640 by 480
    And the survey backend was asked for a cutout of 640 by 480 pixels over 0.5 by 0.375 degrees

    Examples:
      | backend   | survey         |
      | skyview   | DSS2 Red       |
      | hips2fits | CDS/P/DSS2/red |

  Scenario: A null field returns the next exposures to the optics' own
    Given the camera is connected with the survey backend stubbed
    And the survey backend returns a healthy FITS cutout
    When I POST a field of 0.5 degrees to the field endpoint
    And I POST a null field to the field endpoint
    Then the position response status is 204
    When I GET the optics endpoint
    Then the optics response reports a field of 0.1379 by 0.1034 degrees over 640 by 480 pixels
    And the optics response reports a plate scale of 0.7756 by 0.7756 arcseconds per pixel
    When I StartExposure with default parameters
    Then the resulting image has dimensions 640 by 480
    And the survey backend was asked for a cutout of 640 by 480 pixels over 0.1379 by 0.1034 degrees

  Scenario Outline: A field that is missing, not a number, out of range or too tall is refused and the field stands
    Given the camera's sensor is <width> by <height> pixels
    And the camera is connected with the survey backend stubbed
    When I POST a field of 0.5 degrees to the field endpoint
    And I POST the field body <body> to the field endpoint
    Then the position response status is 400
    When I GET the optics endpoint
    Then the optics response reports a field 0.5 degrees wide

    Examples:
      | width | height | body                   |
      | 640   | 480    | {}                     |
      | 640   | 480    | {"fov_x_deg": "wide"}  |
      | 640   | 480    | {"fov_x_deg": true}    |
      | 640   | 480    | {"fov_x_deg": 1e400}   |
      | 640   | 480    | {"fov_x_deg": 0}       |
      | 640   | 480    | {"fov_x_deg": -2.5}    |
      | 640   | 480    | {"fov_x_deg": 180.5}   |
      | 480   | 640    | {"fov_x_deg": 150}     |
      | 640   | 480    | { this is not json     |

  Scenario: A field of 180 degrees is taken
    Given the camera is connected with the survey backend stubbed
    When I POST a field of 180 degrees to the field endpoint
    Then the position response status is 204
    When I GET the optics endpoint
    Then the optics response reports a field 180 degrees wide

  Scenario: POST while disconnected returns 409
    Given the camera is started but not connected
    When I POST a field of 0.5 degrees to the field endpoint
    Then the position response status is 409
    When I GET the optics endpoint
    Then the optics response reports a field of 0.1379 by 0.1034 degrees over 640 by 480 pixels

  Scenario: A disconnect returns the field to the optics' own
    Given the camera is connected with the survey backend stubbed
    When I POST a field of 0.5 degrees to the field endpoint
    And I disconnect the camera
    And I GET the optics endpoint
    Then the optics response reports a field of 0.1379 by 0.1034 degrees over 640 by 480 pixels
    When I connect the camera
    And I GET the optics endpoint
    Then the optics response reports a field of 0.1379 by 0.1034 degrees over 640 by 480 pixels

  Scenario: A field asked for while an exposure is in flight is the next exposure's
    Given the camera is connected with the survey backend stubbed
    And the survey backend returns a healthy FITS cutout
    When I StartExposure lasting 2 seconds
    And I POST a field of 0.5 degrees to the field endpoint
    Then the position response status is 204
    And the resulting image has dimensions 640 by 480
    And the survey backend was asked for a cutout of 640 by 480 pixels over 0.1379 by 0.1034 degrees
    When I StartExposure with default parameters
    Then the resulting image has dimensions 640 by 480
    And the survey backend was asked for a cutout of 640 by 480 pixels over 0.5 by 0.375 degrees
