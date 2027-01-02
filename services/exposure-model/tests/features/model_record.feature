@serial
Feature: The provider scores its predictions against the frames that follow
  `score_frames` holds each light frame rp has recorded against what the
  provider predicted of it before it was taken: its sky, its target's
  brightest region and the stars it clips. `get_model_record` reads the
  scores and summarises them per filter, target, kind of prediction and
  night, each as measured over predicted. Neither moves anything
  (docs/services/exposure-model.md § The scored record).

  A frame is scored once `grade_frames` has graded it, because a grade can
  say that the frame was taken through cloud.

  A frame from before the first fit is held against that fit, and scored
  apart as in sample. What was known of a target before it was imaged is held
  against its first frames, with the sub each of the two would have chosen.
  A target whose frames never tell its brightness is named.

  The frames are the made ones of the sky model's scenarios: a month of
  5-minute exposures from January 2026 under a known sky. Later ones begin
  after the scenario's own clock, so they follow every prediction it made.

  Background:
    Given a simulated camera behind a flat panel with these modes:
      | readout_mode         | gain | bias_adu | e_per_adu | read_noise_e | compresses_from_adu |
      | High Gain Mode 16BIT | 56   | 487.3    | 0.337     | 1.3          | -                   |
    And the simulated train holds a filter wheel with "L" and "Ha", switched off
    And the simulated camera's dark exposures are "30s, 1m, 2m, 5m, 10m"
    And a sky with an airmass term of 0.45 and an extinction of 0.12, where moonlight adds per nanoLambert:
      | filter | e_per_s |
      | L      | 0.012   |
      | Ha     | 0.00006 |
    And the brightest regions of these targets collect:
      | target | filter | e_per_s |
      | m31    | L      | 40      |
      | m-51   | L      | 30      |
    And rp's data directory holds a month of light frames under that sky of these targets:
      | target | ra_hours | dec_degrees | filter | dark_e_per_s | frames    |
      | m31    | 0.712    | 41.27       | L      | 0.80         | all night |
      | m-51   | 13.498   | 47.20       | L      | 0.60         | all night |
      | m-51   | 13.498   | 47.20       | Ha     | 0.020        | all night |
    And rp is running with the simulated train and exposure-model registered as a tool provider
    And the MCP client has characterized the simulated camera
    And rp's target store holds "m31" at 0.712 h and 41.27°
    And rp's target store holds the catalogue's "M 51" as "m-51"

  Scenario: Frames taken after a fit score apart from those it was made from
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And 12 light frames of "m31" in "L" are taken from now on, under a sky 1.25 times as bright
    And the MCP client calls "grade_frames" with {"train_id": "main", "only_new": true}
    And the MCP client calls "score_frames" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/warnings" should have 0 entries
    When the MCP client calls "get_model_record" with {}
    Then the tool call should succeed
    And the tool result "/records" should have 1 entries
    And the tool result "/records/0/sky/out_of_sample/all/frames" should be the number 12.0
    And the tool result "/records/0/sky/out_of_sample/all/median_ratio" should be within 4 percent of 1.25
    And the tool result "/records/0/sky/in_sample/all/median_ratio" should be within 2 percent of 1.0
    And in the tool result "/records/0/sky/out_of_sample/by_kind" the entry whose kind is "target" should have frames 12
    And in the tool result "/records/0/sky/in_sample/by_filter" the entry whose filter is "Ha" should have a median_ratio between 0.97 and 1.03

  Scenario: Scoring the same frames again keeps one score of each
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And 6 light frames of "m31" in "L" are taken from now on, under a sky 1.0 times as bright
    And the MCP client calls "grade_frames" with {"train_id": "main", "only_new": true}
    And the MCP client calls "score_frames" with {"train_id": "main"}
    And the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "score_frames" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/frames/new" should be the number 0.0
    When the MCP client calls "get_model_record" with {"target": "m31", "frames": true}
    Then the tool result "/records/0/sky/out_of_sample/all/frames" should be the number 6.0
    And the tool result "/records/0/scores/0/target" should be "m31"

  Scenario: A catalogue estimate is held against the target's first frames
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "grade_frames" with {"train_id": "main", "only_new": true}
    And the MCP client calls "score_frames" with {"train_id": "main"}
    Then the tool call should succeed
    When the MCP client calls "get_model_record" with {"filter": "L"}
    Then in the tool result "/records/0/first_frames/targets" the entry whose target is "m-51" should have kind "galaxy"
    And in the tool result "/records/0/first_frames/targets" the entry whose target is "m31" should have kind "other"
    And the tool result "/records/0/first_frames/targets/0/measured/e_per_s" should be within 5 percent of 30.0
    And in the tool result "/records/0/first_frames/by_kind" the entry whose kind is "galaxy" should have judged 1
    And in the tool result "/records/0/first_frames/by_kind" the entry whose kind is "other" should have clipped 0
    And in the tool result "/records/0/highlights/catalogue/by_kind" the entry whose kind is "galaxy" should have a median_ratio between 0.01 and 100

  Scenario: A recommendation is kept and scored
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "recommend_exposures" with {"train_id": "main", "target": "m31", "total": "4h", "ratio": [{"filter": "L", "parts": 1}]}
    And 5 light frames of "m31" in "L" are taken from now on, under a sky 1.0 times as bright
    And the MCP client calls "grade_frames" with {"train_id": "main", "only_new": true}
    And the MCP client calls "score_frames" with {"train_id": "main"}
    Then the tool call should succeed
    When rp is restarted
    And the MCP client calls "get_model_record" with {"recommendations": true}
    Then the tool result "/records/0/recommendations" should have 1 entries
    And the tool result "/records/0/recommendations/0/sub" should be "30s"
    And the tool result "/records/0/recommended_sky/all/frames" should be the number 5.0
    And the tool result "/records/0/highlights/measured/all/median_ratio" should be within 5 percent of 1.0

  Scenario: A target deleted from rp's store keeps what the catalogue said of it
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "grade_frames" with {"train_id": "main", "only_new": true}
    And the MCP client calls "score_frames" with {"train_id": "main"}
    And the MCP client calls "delete_target" with {"slug": "m-51"}
    Then the tool call should succeed
    When the MCP client calls "score_frames" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/warnings/0" should mention "target 'm-51' has no row to estimate it by"
    When the MCP client calls "get_model_record" with {"filter": "L"}
    Then in the tool result "/records/0/first_frames/by_kind" the entry whose kind is "galaxy" should have judged 1

  Scenario: A frame is not scored before it has a grade
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "grade_frames" with {"train_id": "main"}
    And 6 light frames of "m31" in "L" are taken from now on, under a sky 1.0 times as bright
    And the MCP client calls "score_frames" with {"train_id": "main", "only_new": true}
    Then the tool call should succeed
    And the tool result "/frames/ungraded" should be the number 6.0
    When the MCP client calls "grade_frames" with {"train_id": "main", "only_new": true}
    And the MCP client calls "score_frames" with {"train_id": "main", "only_new": true}
    Then the tool result "/frames/ungraded" should be the number 0.0
    And the tool result "/frames/new" should be the number 6.0

  Scenario: Frames without a fit have no sky score, and the record of no frame is empty
    When the MCP client calls "get_model_record" with {}
    Then the tool call should succeed
    And the tool result "/records" should have 0 entries
    When the MCP client calls "grade_frames" with {"train_id": "main", "only_new": true}
    And the MCP client calls "score_frames" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/sky/scored" should be the number 0.0
    And the tool result "/sky/left_out/0/reason" should mention "the camera has no sky fit"
    When the MCP client calls "score_frames" with {"train_id": "main", "first_night": "yesterday"}
    Then the tool call should return an error
    And the error message should contain "first_night 'yesterday' is not a YYYY-MM-DD night date"
