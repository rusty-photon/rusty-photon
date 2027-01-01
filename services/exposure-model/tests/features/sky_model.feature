@serial
Feature: The provider fits the sky to the frames rp has recorded
  `fit_sky_model` reads what rp recorded of a train's light frames and fits
  how bright the sky is: per target, filter and camera mode the dark level,
  in electrons per second in one pixel, and per filter how much moonlight
  adds for each nanoLambert of the moonlit sky. It moves nothing, says which
  frames it left out and why, keeps the fit and publishes it to rp.
  `predict_sky` answers from the newest fit what a frame's sky is at a time,
  and says what the answer rests on
  (docs/services/exposure-model.md § The sky model).

  The frames these scenarios fit are made: each exposure document in rp's
  data directory records the background a known sky gives a camera with the
  mode below, 5-minute exposures from the nights of January 2026 at a site in
  Seattle, with 3 % of scatter. One in 25 reads 60 % too bright, as thin
  cloud does.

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
      | target | ra_hours | dec_degrees | filter | dark_e_per_s | frames          |
      | m31    | 0.712    | 41.27       | L      | 0.80         | all night       |
      | m81    | 9.926    | 69.07       | L      | 0.60         | all night       |
      | m81    | 9.926    | 69.07       | Ha     | 0.020        | all night       |
      | vdb-34 | 5.680    | -2.60       | Ha     | 0.030        | all night       |
      | m45    | 3.790    | 24.12       | Ha     | 0.050        | with a Moon up  |
    And rp is running with the simulated train and exposure-model registered as a tool provider

  Scenario: The fit finds the sky the frames were taken under and publishes it to rp
    Given the MCP client has characterized the simulated camera
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/airmass_term" should be within 10 percent of 0.45
    And the tool result "/airmass_term_fitted" should be true
    And the tool result "/extinction_mag_per_airmass" should be within 15 percent of 0.12
    And the tool result "/extinction_fitted" should be true
    And the fitted filters should have these scales within 5 percent:
      | filter | scale_e_per_s_per_nl |
      | L      | 0.012                |
      | Ha     | 0.00006              |
    And the fitted targets should have these dark levels within 4 percent:
      | target | filter | rate_e_per_s |
      | m31    | L      | 0.80         |
      | m81    | L      | 0.60         |
      | m81    | Ha     | 0.020        |
      | vdb-34 | Ha     | 0.030        |
    And the fit left frames out because "too few clear moon-down frames of m45 in Ha"
    And the tool result "/published" should be true
    When rp is restarted
    And the MCP client calls "get_exposure_model" with {}
    Then the tool result "/camera_modes" should have 1 entries
    And the tool result "/sky_filters" should have 2 entries
    And the tool result "/sky_filters/0/applies" should be true
    And the tool result "/typical_dark_levels" should have 2 entries
    And the tool result "/target_dark_levels" should have 4 entries

  Scenario: Frames the fit cannot use are left out, counted by reason
    Given the MCP client has characterized the simulated camera
    And rp's data directory also holds light frames that the fit cannot use:
      | target | filter | what is wrong          | frames |
      | m31    | L      | a sky temperature of -5 | 4      |
      | m31    | L      | a gain of 0            | 3      |
      | m31    | L      | no background          | 2      |
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the fit left 4 frames out because "the sky temperature was above -20 °C"
    And the fit left 3 frames out because "no measured camera mode at 1x1, readout mode High Gain Mode 16BIT, gain 0, offset 30"
    And the fit left 2 frames out because "rp measured no background"

  Scenario: Frames through thin cloud are left out, though the sky temperature reads clear
    Given the MCP client has characterized the simulated camera
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And a run of 12 light frames of "m45" in "Ha" is taken, where thin cloud makes frames 6 to 9 read 15 percent brighter
    And the MCP client calls "fit_sky_model" with {"train_id": "main"}
    Then the tool call should succeed
    And the fit left 4 more frames out than the one before the run because "its background was more than 5 % above frames before and after it"

  Scenario: A prediction rests on the target's own dark level, or on the typical one
    Given the MCP client has characterized the simulated camera
    And rp's target store holds "vdb-34" at 5.680 h and -2.60°
    And rp's target store holds "m78" at 5.779 h and 0.08°
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "predict_sky" with {"train_id": "main", "target": "vdb-34", "filter": "Ha", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "time": "2026-01-18T06:00:00Z"}
    Then the tool call should succeed
    And the tool result "/dark_level/basis" should be "target"
    And the tool result "/dark_level/rate_e_per_s" should be within 4 percent of 0.030
    And the tool result "/moonlight_e_per_s" should be the number 0
    And the tool result "/moon" should be null
    And the predicted sky should be within 4 percent of the made sky
    When the MCP client calls "predict_sky" with {"train_id": "main", "target": "vdb-34", "filter": "Ha", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "time": "2026-01-04T06:00:00Z"}
    Then the predicted sky should be within 6 percent of the made sky
    When the MCP client calls "predict_sky" with {"train_id": "main", "target": "m78", "filter": "Ha", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "time": "2026-01-18T06:00:00Z"}
    Then the tool result "/dark_level/basis" should be "typical"
    And the tool result "/dark_level/rate_e_per_s" should be within 4 percent of 0.025

  Scenario: A prediction the fit does not hold is refused
    Given the MCP client has characterized the simulated camera
    And rp's target store holds "vdb-34" at 5.680 h and -2.60°
    When the MCP client calls "predict_sky" with {"train_id": "main", "target": "vdb-34", "filter": "Ha", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}
    Then the tool call should return an error
    And the error message should contain "camera 'main-cam' has no sky fit; run fit_sky_model first"
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "predict_sky" with {"train_id": "main", "target": "vdb-34", "filter": "Ha", "readout_mode": "High Gain Mode 16BIT", "gain": 0, "offset": 30, "time": "2026-01-18T06:00:00Z"}
    Then the tool call should return an error
    And the error message should contain "the sky fit has no dark level in filter 'Ha' at 1x1, readout mode High Gain Mode 16BIT, gain 0, offset 30"
    When the MCP client calls "predict_sky" with {"train_id": "main", "target": "vdb-34", "filter": "Ha", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "time": "2026-01-18T18:00:00Z"}
    Then the tool call should return an error
    And the error message should contain "the target is below the horizon"

  Scenario: A prediction for a time by day or in twilight is refused
    Given the MCP client has characterized the simulated camera
    And rp's target store holds "m81" at 9.926 h and 69.07°
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "predict_sky" with {"train_id": "main", "target": "m81", "filter": "Ha", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "time": "2026-01-18T20:00:00Z"}
    Then the tool call should return an error
    And the error message should contain "the Sun is at 21.9° at 2026-01-18T20:00:00Z, above predict.max_sun_altitude_degrees (-17°), and the model knows only the night sky; name a time in the dark, which get_night answers"
    When the MCP client calls "predict_sky" with {"train_id": "main", "target": "m81", "filter": "Ha", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "time": "2026-01-19T01:45:00Z"}
    Then the tool call should return an error
    And the error message should contain "the Sun is at -9.1° at 2026-01-19T01:45:00Z, above predict.max_sun_altitude_degrees (-17°), and the model knows only the night sky"
    When the MCP client calls "predict_sky" with {"train_id": "main", "target": "m81", "filter": "Ha", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30, "time": "2026-01-19T04:00:00Z"}
    Then the tool call should succeed

  Scenario: A camera without a measured mode has no fit
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    Then the tool call should return an error
    And the error message should contain "camera 'main-cam' has no measured mode; run characterize_mode first"

  Scenario: Every fit is kept and the newest is current
    Given the MCP client has characterized the simulated camera
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "fit_sky_model" with {"train_id": "main", "last_night": "2026-01-20"}
    And the MCP client calls "get_sky_fits" with {}
    Then the tool result "/sky_fits" should have 1 entries
    And the tool result "/sky_fits/0/last_night" should be "2026-01-20"
    When the MCP client calls "get_sky_fits" with {"history": true}
    Then the tool result "/sky_fits" should have 2 entries

  Scenario: The provider's sky tools are in rp's catalog
    When the MCP client lists available tools
    Then the tool list should include "fit_sky_model"
    And the tool list should include "get_sky_fits"
    And the tool list should include "predict_sky"
