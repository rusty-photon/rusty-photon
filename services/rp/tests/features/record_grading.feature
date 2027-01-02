@serial
Feature: rp stores a light frame's grade and answers its verdict
  `record_grading` takes the exposure document of a light frame and the
  frame's grade, what a grader measured of it, and stores the grade as the
  document's `grading` section with the time rp stored it, `graded_at`. A
  second grade replaces the first whole. The grade holds no verdict: rp
  answers it, `good` or `rejected`, at the thresholds in force for the
  frame's target, with every metric that fails one, and progress counts the
  frame by the same verdict.

  A threshold is the target's own, else `target_store.default_grading`'s.
  Set in neither, `min_transparency` is 0.9, `max_background_rise` 1.06,
  `max_hfr_ratio` 1.4 and `min_star_count_ratio` 0.25, and the absolute
  thresholds are not judged.

  These scenarios run rp with train `main` of the simulator's camera and
  filter wheel and the documented naming templates, and grade a frame rp
  took itself.

  See docs/services/rp.md § Recording a grade.

  Scenario: A grade is stored with the frame, and the frame no longer counts as good
    Given rp is running with a capture rig, naming templates and a data directory of its own
    And the MCP client has captured a Red frame of a target "M31" that asks for it
    When the MCP client calls "get_target" for slug "m31"
    Then the reported progress should be exactly:
      | filter | binning | exposure_duration | good | total | desired_count |
      | Red    | 1x1     | 100ms             | 1    | 1     | 4             |
    When the MCP client records the captured frame's grade {"hfr": 2.61, "star_count": 26632, "hfr_ratio": 1.02, "star_count_ratio": 0.98, "background_rise": 1.09, "bias_adu": 491.09, "transparency": 0.87, "no_transparency": null, "worth": 0.7, "guided_throughout": true, "offset_arcsec": 15.4}
    Then the tool call should succeed
    And the tool result at "/verdict" should be the JSON "rejected"
    And the tool result at "/failing" should be the JSON ["transparency", "background_rise"]
    When the MCP client calls "list_frames" with the JSON {"train_id": "main"}
    Then the first listed frame's grading, stored just now, should otherwise be the JSON {"hfr": 2.61, "star_count": 26632, "hfr_ratio": 1.02, "star_count_ratio": 0.98, "background_rise": 1.09, "bias_adu": 491.09, "transparency": 0.87, "no_transparency": null, "worth": 0.7, "guided_throughout": true, "offset_arcsec": 15.4}
    When the MCP client calls "get_target" for slug "m31"
    Then the reported progress should be exactly:
      | filter | binning | exposure_duration | good | total | desired_count |
      | Red    | 1x1     | 100ms             | 0    | 1     | 4             |

  Scenario: A second grade replaces the first whole
    Given rp is running with a capture rig, naming templates and a data directory of its own
    And the MCP client has captured a Red frame of a target "M31" that asks for it
    When the MCP client records the captured frame's grade {"transparency": 0.5, "hfr_ratio": 8.0}
    Then the tool result at "/failing" should be the JSON ["transparency", "hfr_ratio"]
    When the MCP client records the captured frame's grade {"no_transparency": "unsolved", "star_count_ratio": 0.9}
    Then the tool result at "/verdict" should be the JSON "good"
    And the tool result at "/failing" should be the JSON []
    When the MCP client calls "list_frames" with the JSON {"train_id": "main"}
    Then the first listed frame's grading, stored just now, should otherwise be the JSON {"hfr": null, "star_count": null, "hfr_ratio": null, "star_count_ratio": 0.9, "background_rise": null, "bias_adu": null, "transparency": null, "no_transparency": "unsolved", "worth": null, "guided_throughout": null, "offset_arcsec": null}

  Scenario: The target's thresholds come before the configured ones
    Given rp is configured with the target-store default grading {"min_transparency": 0.8, "max_hfr_ratio": 1.2}
    And rp is running with a capture rig, naming templates and a data directory of its own
    And the MCP client has captured a Red frame of a target "M31" that asks for it
    When the MCP client records the captured frame's grade {"transparency": 0.85, "hfr_ratio": 1.3}
    Then the tool result at "/failing" should be the JSON ["hfr_ratio"]
    Given the MCP client has set its grading to {"max_hfr_ratio": 1000, "min_transparency": null}
    When the MCP client records the captured frame's grade {"transparency": 0.85, "hfr_ratio": 1.3}
    Then the tool result at "/verdict" should be the JSON "good"

  Scenario Outline: A grade that is not one is refused and nothing is stored
    Given rp is running with a capture rig, naming templates and a data directory of its own
    And the MCP client has captured a Red frame of a target "M31" that asks for it
    When the MCP client records the captured frame's grade <grade>
    Then the tool call should return an error
    And the error message should contain "<message>"
    When the MCP client calls "list_frames" with the JSON {"train_id": "main"}
    Then the tool result at "/frames/0/grading" should be the JSON null

    Examples:
      | grade                                                | message                                       |
      | {"transparency": 87}                                 | grade.transparency must be a number in [0, 1] |
      | {"transparency": 0.9, "no_transparency": "unsolved"} | both transparency and no_transparency         |
      | {"verdict": "good"}                                  | unknown field `verdict`                       |

  Scenario: A frame rp does not hold, or that is no light frame, has no grade
    Given rp is running with a capture rig, naming templates and a data directory of its own
    And an MCP client connected to rp
    When the MCP client calls "record_grading" with the JSON {"document_id": "5b0d1c52-6f1c-4d0e-9d6f-0d9b6c1f2a3e", "grade": {}}
    Then the tool call should return an error
    And the error message should contain "document not found"
    When the MCP client calls "capture" with camera "main-cam" for 100 ms and frame_type "Dark"
    And the MCP client records the captured frame's grade {"hfr": 2.0}
    Then the tool call should return an error
    And the error message should contain "is not of a Light frame"
