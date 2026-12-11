@serial
Feature: Dark frames
  StartExposure takes a dark frame (Light = false) on every model, as ASCOM
  requires (E4). A camera with no mechanical shutter (HasShutter false)
  ignores Light: the dark is taken exactly as a light frame is, so it holds
  whatever light reaches the sensor, and the client darkens the camera
  itself. A camera with a mechanical shutter (HasShutter true) has it closed
  for a dark and left to the camera for a light frame, commanded on every
  exposure, so a light frame after a dark is not taken behind a closed
  shutter.

  The default simulated camera, QHY178M-Simulated, has no shutter. The
  service started with a simulated camera that has one gives that camera
  qhyccd-rs's simulated mechanical shutter. A simulated light frame is a
  scene of 1000 ADU rising across the frame past 2000 ADU; a frame behind the
  closed simulated shutter holds the sensor's 1000 ADU bias level and read
  noise only, no pixel above 2000 ADU.

  Scenario: A shutterless camera takes a dark frame as it takes a light frame
    Given the qhy-camera service running with the simulation backend
    And camera device 0 is connected
    And camera device 0 reports HasShutter as false
    When I StartExposure on camera device 0 with BinX 1 BinY 1 NumX 64 NumY 48 StartX 0 StartY 0 Duration 0.01 Light false
    And the exposure on camera device 0 completes
    Then camera device 0 reports ImageReady as true
    And camera device 0 returns an ImageArray of 64 by 48
    And some pixel of the ImageArray from camera device 0 reads above 2000 ADU

  Scenario: A camera with a mechanical shutter takes a dark frame behind its closed shutter
    Given the qhy-camera service running with a simulated camera that has a mechanical shutter
    And camera device 0 is connected
    And camera device 0 reports HasShutter as true
    When I StartExposure on camera device 0 with BinX 1 BinY 1 NumX 64 NumY 48 StartX 0 StartY 0 Duration 0.01 Light false
    And the exposure on camera device 0 completes
    Then camera device 0 reports ImageReady as true
    And camera device 0 returns an ImageArray of 64 by 48
    And no pixel of the ImageArray from camera device 0 reads above 2000 ADU

  Scenario: A light frame after a dark frame is taken with the shutter left to the camera
    Given the qhy-camera service running with a simulated camera that has a mechanical shutter
    And camera device 0 is connected
    When I StartExposure on camera device 0 with BinX 1 BinY 1 NumX 64 NumY 48 StartX 0 StartY 0 Duration 0.01 Light false
    And the exposure on camera device 0 completes
    And I StartExposure on camera device 0 with BinX 1 BinY 1 NumX 64 NumY 48 StartX 0 StartY 0 Duration 0.01 Light true
    And the exposure on camera device 0 completes
    Then camera device 0 returns an ImageArray of 64 by 48
    And some pixel of the ImageArray from camera device 0 reads above 2000 ADU
