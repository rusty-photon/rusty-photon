@serial
Feature: A session's end keeps the exposure model current
  `session-runner`'s `exposure_model.json` asks the provider, through rp, to
  grade the nights that have frames without a grade, fit the sky, take the
  targets' highlights and score the frames it has not scored yet. A night
  runs it at each session's end, whatever the weather.
  So rp must not gate the four tools: the refusal of a gated call pauses the
  run until the roof opens
  (docs/services/session-runner.md § exposure_model.json).

  Background:
    Given a simulated camera behind a flat panel with these modes:
      | readout_mode         | gain | bias_adu | e_per_adu | read_noise_e | compresses_from_adu |
      | High Gain Mode 16BIT | 56   | 487.3    | 0.337     | 1.3          | -                   |
    And a simulated safety monitor that reports safe
    And the simulated train holds a filter wheel with "L" and "Ha", switched off
    And the simulated camera's dark exposures are "30s, 1m, 2m, 5m, 10m"
    And a sky with an airmass term of 0.45 and an extinction of 0.12, where moonlight adds per nanoLambert:
      | filter | e_per_s |
      | L      | 0.012   |
    And the brightest regions of these targets collect:
      | target | filter | e_per_s |
      | m-51   | L      | 30      |
    And rp's data directory holds a month of light frames under that sky of these targets:
      | target | ra_hours | dec_degrees | filter | dark_e_per_s | frames    |
      | m-51   | 13.498   | 47.20       | L      | 0.60         | all night |
    And rp is running with the simulated train and exposure-model registered as a tool provider
    And the MCP client has characterized the simulated camera
    And rp's target store holds the catalogue's "M 51" as "m-51"

  Scenario: The first run grades the backlog, fits a sky and scores it all against that
    When the workflow "exposure_model" runs to its end with {"train_id": "main"}
    And the MCP client calls "get_model_record" with {}
    Then the tool result "/records/0/sky/in_sample/all/median_ratio" should be within 2 percent of 1.0
    And the tool result "/records/0/sky/out_of_sample/all" should be null
    And in the tool result "/records/0/first_frames/by_kind" the entry whose kind is "galaxy" should have estimated true
    When the MCP client calls "get_highlights" with {"target": "m-51"}
    Then the tool result "/highlights/0/peak_e_per_s" should be within 5 percent of 30.0
    When 6 light frames of "m-51" in "L" are taken from now on, under a sky 1.25 times as bright
    And the workflow "exposure_model" runs to its end with {"train_id": "main"}
    And the MCP client calls "get_model_record" with {}
    Then the tool result "/records/0/sky/out_of_sample/all/frames" should be the number 6.0

  Scenario: A session the roof ended keeps the model current too
    When the simulated safety monitor reports unsafe
    And rp reads the conditions as unsafe
    And the workflow "exposure_model" runs to its end with {"train_id": "main"}
    And the MCP client calls "get_model_record" with {}
    Then the tool result "/records/0/sky/in_sample/all/median_ratio" should be within 2 percent of 1.0
