@serial
Feature: The provider grades the light frames rp has recorded
  `grade_frames` measures each light frame of a train against the frames
  taken with it: how much of the guide stars' light reached it, how far its
  background stands above that of the darker frames around it, how sharp it
  is and how many stars it shows. It records each grade in the frame's
  document through rp, which judges it at the target's thresholds, and it
  moves nothing. The sky fit leaves out a frame that its grade reads cloud
  in (docs/services/exposure-model.md § The grade).

  The frames are made ones, a month of 5-minute exposures from January 2026
  under a known sky. They record no guiding, as frames without a guider do.

  Background:
    Given a simulated camera behind a flat panel with these modes:
      | readout_mode         | gain | bias_adu | e_per_adu | read_noise_e | compresses_from_adu |
      | High Gain Mode 16BIT | 56   | 487.3    | 0.337     | 1.3          | -                   |
    And the simulated train holds a filter wheel with "L" and "Ha", switched off
    And a sky with an airmass term of 0.45 and an extinction of 0.12, where moonlight adds per nanoLambert:
      | filter | e_per_s |
      | L      | 0.012   |
      | Ha     | 0.00006 |
    And rp's data directory holds a month of light frames under that sky of these targets:
      | target | ra_hours | dec_degrees | filter | dark_e_per_s | frames         |
      | m81    | 9.926    | 69.07       | L      | 0.60         | all night      |
      | m45    | 3.790    | 24.12       | Ha     | 0.050        | with a Moon up |
    And rp is running with the simulated train and exposure-model registered as a tool provider

  Scenario: Cloud that only the guide stars show rejects a frame and keeps it out of the fit
    Given the MCP client has characterized the simulated camera
    When a run of 12 guided light frames of "m45" in "Ha" is taken, where cloud takes 30 percent of the guide stars' light on frames 6 to 9
    And the MCP client calls "grade_frames" with {"train_id": "main", "first_night": "2026-01-17", "last_night": "2026-01-17"}
    Then the tool call should succeed
    And the tool result "/nights" should have 1 entries
    And in the tool result "/failing" the entry whose metric is "transparency" should have frames 4
    And the tool result "/background_against_transparency" should be the number 0.0
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the fit left 4 frames out because "its transparency was below 0.9"

  Scenario: Nights that are graded are passed over until a frame is added
    Given the MCP client has characterized the simulated camera
    When the MCP client calls "grade_frames" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/frames/failed" should have 0 entries
    When the MCP client calls "grade_frames" with {"train_id": "main", "only_new": true}
    Then the tool result "/frames/graded" should be the number 0.0
    And the tool result "/nights" should have 0 entries
    When a run of 12 guided light frames of "m45" in "Ha" is taken, where cloud takes 30 percent of the guide stars' light on frames 6 to 9
    And the MCP client calls "grade_frames" with {"train_id": "main", "only_new": true}
    Then the tool result "/nights/0" should be "2026-01-17"
    And the tool result "/nights" should have 1 entries

  Scenario: A night is taken again for a FITS header that was left behind its grade
    Given the MCP client has characterized the simulated camera
    When a run of 12 guided light frames of "m45" in "Ha" is taken, where cloud takes 30 percent of the guide stars' light on frames 6 to 9
    And the FITS file of the run's frame 7 is write-protected
    And the MCP client calls "grade_frames" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/frames/failed" should have 0 entries
    And the tool result "/fits_headers/behind" should be the number 1.0
    And the FITS header of the run's frame 6 should have the verdict "rejected"
    And the FITS header of the run's frame 7 should have the verdict "ungraded"
    When the FITS file of the run's frame 7 is no longer write-protected
    And the MCP client calls "grade_frames" with {"train_id": "main", "only_new": true}
    Then the tool result "/nights" should have 1 entries
    And the tool result "/nights/0" should be "2026-01-17"
    And the tool result "/fits_headers/behind" should be the number 0.0
    And the FITS header of the run's frame 7 should have the verdict "rejected"
    When the MCP client calls "grade_frames" with {"train_id": "main", "only_new": true}
    Then the tool result "/nights" should have 0 entries

  Scenario: Frames of a camera mode without a measurement are graded again once it has one
    When a run of 12 guided light frames of "m45" in "Ha" is taken, where cloud takes 30 percent of the guide stars' light on frames 6 to 9
    And the MCP client calls "grade_frames" with {"train_id": "main", "first_night": "2026-01-17", "last_night": "2026-01-17"}
    Then the tool call should succeed
    And in the tool result "/failing" the entry whose metric is "transparency" should have frames 4
    And no graded frame should have a background rise
    When the MCP client characterizes the simulated camera
    And the MCP client calls "grade_frames" with {"train_id": "main", "first_night": "2026-01-17", "last_night": "2026-01-17", "only_new": true}
    Then the tool result "/nights" should have 1 entries
    And some graded frames should have a background rise

  Scenario: The grader is in rp's catalog
    When the MCP client lists available tools
    Then the tool list should include "grade_frames"
