@serial
Feature: Sky-flat workflow document
  The shipped sky_flat.json points the mount at the zenith — right
  ascension from get_local_sidereal_time, declination from the
  site_latitude_degrees parameter — turns tracking off, and captures
  per-filter twilight flats, re-scaling the exposure after every frame
  against the measured median (the sky, unlike a flat panel, keeps
  changing). In-band frames count toward the filter's plan; a sky pinned
  against the operator's exposure bounds closes the twilight window and
  ends the run with a partial report. The imaging train's cover is
  opened at every start, before the mount unparks, and closed in a
  finally that runs however the run ends.

  Every flat is captured at the binning, readout mode, gain and offset
  the run names, the settings of the lights the flats calibrate, and a
  setting named null is left as the camera has it. The simulator's
  camera has one readout mode, "Default", and implements neither Gain
  nor Offset, so the run names that mode and null for the gain and the
  offset: a mode the camera does not list, or a gain it does not have,
  would fail the first capture.

  OmniSim's image content does not track exposure duration, so this
  feature pins the end-to-end plumbing: a 0.5 target ADU fraction with
  1.0 tolerance makes every simulated frame land in-band (a median can
  never stray more than 100% from half of max_adu), so the frame counts
  are exact. The adaptation math — rescale-always, discards, both window
  closures, the attempt budget, the target computed from the max_adu
  read after the first frame — is pinned by the engine's exec tests
  running the shipped document against scripted medians.

  Scenario: Sky flats are captured at the zenith across the filter plan and the mount parks
    Given a running Alpaca simulator
    And a flat plan of 2 "Luminance" flats and 2 "Red" flats
    And an observing site where it is astronomical night
    And the simulated mount matches the site and points at the zenith
    And rp is running with a camera, a mount, a filter wheel, and session-runner running the "sky_flat" workflow with parameters:
      | site_latitude_degrees | 0       |
      | tolerance             | 1.0     |
      | initial_duration      | 100ms   |
      | min_exposure_duration | 10ms    |
      | max_exposure_duration | 500ms   |
      | binning               | 1x1     |
      | readout_mode          | Default |
      | gain                  | null    |
      | offset                | null    |
    And an SSE client is watching rp's event stream
    When a run is started
    And the workflow document runs to completion
    Then the run should report "complete"
    And the SSE stream should show exactly 1 "unpark_complete" event
    And the SSE stream should show exactly 1 "slew_complete" event
    And the SSE stream should show exactly 4 "exposure_complete" events
    And the SSE stream should show exactly 1 "park_complete" event

  Scenario: A closed cover on the imaging train is opened before the mount unparks and closed when the run ends
    Given a running Alpaca simulator
    And a flat plan of 2 "Luminance" flats and 2 "Red" flats
    And an observing site where it is astronomical night
    And the simulated mount matches the site and points at the zenith
    And the simulator's cover starts closed
    And rp is running with a camera, a mount, a filter wheel, the simulator's cover in the imaging train, and session-runner running the "sky_flat" workflow with parameters:
      | site_latitude_degrees | 0       |
      | tolerance             | 1.0     |
      | initial_duration      | 100ms   |
      | min_exposure_duration | 10ms    |
      | max_exposure_duration | 500ms   |
      | binning               | 1x1     |
      | readout_mode          | Default |
      | gain                  | null    |
      | offset                | null    |
    And an SSE client is watching rp's event stream
    When a run is started
    And the workflow document runs to completion
    Then the run should report "complete"
    And the SSE stream should show exactly 1 "open_cover_complete" event
    And at least 1 "unpark_complete" event should follow the first "open_cover_complete" on the stream
    # The run's finally closes the cover after the park.
    And the SSE stream should show exactly 1 "close_cover_complete" event
    And at least 1 "close_cover_complete" event should follow the first "park_complete" on the stream
    And the simulator's cover should be closed
