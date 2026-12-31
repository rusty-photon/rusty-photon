@serial
Feature: The provider recommends the goals of a target
  `recommend_exposures` proposes a target's goals for a total time and a
  ratio across filters. Each filter gets its share, the quietest camera mode
  that keeps the target unclipped, and the shortest sub that swamps the read
  noise with the sky the filter is typically imaged under. Stars that sub
  clips get a short goal of their own. It writes no goal: the answer's goals
  are in the form `set_goals` takes
  (docs/services/exposure-model.md § The recommendation).

  How bright the target's brightest region is comes from its own frames,
  which `collect_highlights` reads from rp's records, and from its catalogue
  magnitude and size while it has none. The answer says which.

  The frames are the made ones of the sky model's scenarios: a month of
  5-minute exposures under a known sky, taken in the first of the camera's
  modes. Each records the highlight of a target whose brightest region
  collects the rate below, and stars of 1.4 pixels' half-flux radius.

  Background:
    Given a simulated camera behind a flat panel with these modes:
      | readout_mode         | gain | bias_adu | e_per_adu | read_noise_e | compresses_from_adu |
      | High Gain Mode 16BIT | 56   | 487.3    | 0.337     | 1.3          | -                   |
      | Extend Fullwell 2CMS | 0    | 490.1    | 1.296     | 5.4          | 45000               |
    And the simulated train holds a filter wheel with "L", "Ha" and "SII", switched off
    And the simulated camera's dark exposures are "30s, 1m, 2m, 5m, 10m"
    And a sky with an airmass term of 0.45 and an extinction of 0.12, where moonlight adds per nanoLambert:
      | filter | e_per_s |
      | L      | 0.012   |
      | Ha     | 0.00006 |
    And the brightest regions of these targets collect:
      | target | filter | e_per_s |
      | m31    | L      | 40      |
      | m81    | L      | 200     |
    And rp's data directory holds a month of light frames under that sky of these targets:
      | target | ra_hours | dec_degrees | filter | dark_e_per_s | frames    |
      | m31    | 0.712    | 41.27       | L      | 0.80         | all night |
      | m81    | 9.926    | 69.07       | L      | 0.60         | all night |
      | m81    | 9.926    | 69.07       | Ha     | 0.020        | all night |
      | vdb-34 | 5.680    | -2.60       | Ha     | 0.030        | all night |
    And rp is running with the simulated train and exposure-model registered as a tool provider
    And the MCP client has characterized the simulated camera in every mode

  Scenario: Frames that show no target are left out of its highlight, counted by reason
    Given rp's data directory also holds light frames that show no target:
      | target | filter | what is wrong     | frames |
      | m31    | L      | trailed stars     | 4      |
      | m31    | L      | no plate solution | 3      |
    When the MCP client calls "collect_highlights" with {"train_id": "main"}
    Then the tool call should succeed
    And 4 frames should be left out because "its stars are trailed"
    And 3 frames should be left out because "the plate solver found no solution of it"
    And the tool result "/highlights/0/peak_e_per_s" should be within 5 percent of 40.0

  Scenario: The highlights are taken from the frames, kept and published to rp
    When the MCP client calls "collect_highlights" with {"train_id": "main"}
    Then the tool call should succeed
    And the tool result "/highlights" should have 2 entries
    And the tool result "/highlights/0/target" should be "m31"
    And the tool result "/highlights/0/peak_e_per_s" should be within 5 percent of 40.0
    And the tool result "/highlights/0/at_least" should be false
    And the tool result "/highlights/1/target" should be "m81"
    And the tool result "/highlights/1/peak_e_per_s" should be within 1 percent of 73.07
    And the tool result "/highlights/1/at_least" should be true
    And the tool result "/published" should be true
    When the MCP client calls "get_highlights" with {"target": "m31"}
    Then the tool result "/highlights" should have 1 entries
    And the tool result "/highlights/0/basis" should be "measured"
    When rp is restarted
    And the MCP client calls "get_exposure_model" with {}
    Then the tool result "/target_highlights" should have 2 entries
    And the tool result "/target_highlights/0/applies" should be true

  Scenario: The recommended goals are the quietest mode's shortest swamping sub, and set_goals takes them
    Given rp's target store holds "m31" at 0.712 h and 41.27°
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "recommend_exposures" with {"train_id": "main", "target": "m31", "total": "7h", "ratio": [{"filter": "L", "parts": 4}, {"filter": "Ha", "parts": 3}]}
    Then the tool call should succeed
    And the tool result "/recommendations" should have 2 entries
    And the tool result "/recommendations/0/goals/0" should be the JSON {"filter": "L", "binning": "1x1", "integration": "4h", "fallback_sub": "30s", "readout_mode": "High Gain Mode 16BIT", "gain": 56, "offset": 30}
    And the tool result "/recommendations/0/sky/basis" should be "target"
    And the tool result "/recommendations/0/highlight/basis" should be "measured"
    And the tool result "/recommendations/0/highlight/peak_e_per_s" should be within 5 percent of 40.0
    And the tool result "/recommendations/1/goals/0/fallback_sub" should be "10m"
    And the tool result "/recommendations/1/goals/0/integration" should be "3h"
    And the tool result "/recommendations/1/sky/basis" should be "typical"
    And the tool result "/recommendations/1/highlight" should be null
    And a reason of the recommendation for "Ha" should mention "nothing says how bright the target is"
    When the recommended goals are written to "m31"
    Then the tool call should succeed

  Scenario: A target that clips the quiet mode takes the deeper well
    Given rp's target store holds "m81" at 9.926 h and 69.07°
    When rp is restarted with dark exposures of "5m, 10m" for the simulated camera
    And the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "recommend_exposures" with {"train_id": "main", "target": "m81", "total": "2h", "ratio": [{"filter": "L", "parts": 1}]}
    Then the tool call should succeed
    And the tool result "/recommendations/0/goals/0/readout_mode" should be "Extend Fullwell 2CMS"
    And the tool result "/recommendations/0/highlight/at_least" should be true
    And a reason of the recommendation for "L" should mention "High Gain Mode 16BIT, gain 56, offset 30 would clip the target"

  Scenario: A filter without a sky gets its share and no mode or sub
    Given rp's target store holds "m31" at 0.712 h and 41.27°
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "recommend_exposures" with {"train_id": "main", "target": "m31", "total": "3h", "ratio": [{"filter": "SII", "parts": 1}, {"filter": "L", "parts": 2}]}
    Then the tool call should succeed
    And the tool result "/recommendations/0/share" should be "1h"
    And the tool result "/recommendations/0/goals" should have 0 entries
    And a reason of the recommendation for "SII" should mention "the model has no sky for it"
    And the tool result "/recommendations/1/goals/0/integration" should be "2h"

  Scenario: A galaxy without frames is judged by an estimate, which is kept and published as one
    Given rp's target store holds the catalogue's "M 51" as "m-51"
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "recommend_exposures" with {"train_id": "main", "target": "m-51", "total": "4h", "ratio": [{"filter": "L", "parts": 1}]}
    Then the tool call should succeed
    And the tool result "/recommendations/0/highlight/basis" should be "catalogue"
    And the tool result "/recommendations/0/sky/basis" should be "typical"
    And a reason of the recommendation for "L" should mention "an estimate from the catalogue"
    And the tool result "/published" should be true
    When the MCP client calls "get_highlights" with {"target": "m-51"}
    Then the tool result "/highlights/0/estimate/object_type" should be "G"
    And the tool result "/highlights/0/estimate/flux_scale_basis" should be "moonlight"
    When the MCP client calls "get_exposure_model" with {}
    Then the tool result "/target_highlights/0/basis" should be "catalogue"

  Scenario: A star the sub clips gets a short goal of its own
    Given rp's target store holds the catalogue's "Alcyone" as "alcyone"
    When the MCP client calls "fit_sky_model" with {"train_id": "main"}
    And the MCP client calls "recommend_exposures" with {"train_id": "main", "target": "alcyone", "total": "4h", "ratio": [{"filter": "Ha", "parts": 1}]}
    Then the tool call should succeed
    And the tool result "/recommendations/0/goals" should have 2 entries
    And the tool result "/recommendations/0/goals/1/exposure_duration" should be "1s"
    And the tool result "/recommendations/0/stars/brightest/name" should be "Alcyone"
    And the tool result "/recommendations/0/stars/basis" should be "catalogue"
    When the recommended goals are written to "alcyone"
    Then the tool call should succeed

  Scenario: A request that names what is not there is refused
    Given rp's target store holds "m31" at 0.712 h and 41.27°
    When the MCP client calls "recommend_exposures" with {"train_id": "main", "target": "m31", "total": "4h", "ratio": [{"filter": "OIII", "parts": 1}]}
    Then the tool call should return an error
    And the error message should contain "train 'main' has no filter 'OIII' (L, Ha, SII)"
    When the MCP client calls "recommend_exposures" with {"train_id": "main", "target": "m99", "total": "4h", "ratio": [{"filter": "L", "parts": 1}]}
    Then the tool call should return an error
    And the error message should contain "m99"
    When the MCP client calls "recommend_exposures" with {"train_id": "main", "target": "m31", "total": "4h", "binning": "2x2", "ratio": [{"filter": "L", "parts": 1}]}
    Then the tool call should return an error
    And the error message should contain "camera 'main-cam' has no measured mode at 2x2"
