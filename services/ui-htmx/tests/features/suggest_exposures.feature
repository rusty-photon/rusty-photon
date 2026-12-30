Feature: Suggest exposures in the framing view
  The framing view asks exposure-model, through rp's catalog, what goals a
  target needs to be imaged for a total time at a ratio across the filters,
  shows what the answer rests on, and writes the goals the operator accepts
  with rp's set_goals (docs/services/ui-htmx.md § Suggest exposures).

  exposure-model is the real provider over a store seeded before it starts:
  the imaging camera measured at one readout mode, gain and offset, and a sky
  whose typical dark levels cover L, R and OIII and leave Ha and SII out. The
  rig's file naming pattern carries every camera setting's token, and rp
  never reaches the camera.

  Background:
    Given exposure-model holds the imaging camera measured at "High Gain Mode 16BIT", gain 56 and offset 30
    And exposure-model holds a sky with these typical dark levels:
      | filter | e_per_s |
      | L      | 0.7     |
      | R      | 0.3     |
      | OIII   | 0.02    |

  Scenario: The view offers the suggestion, whose form opens on the train's filters
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R, Ha, SII, OIII"
    And I have added the pending target "M 31" with these goals:
      | filter | binning | exposure | frames |
      | L      | 1x1     | 5m       | 40     |
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    And I press Suggest exposures
    Then the suggestion's form asks for "Total integration"
    And the suggestion's ratio reads:
      | filter | parts |
      | L      | 4     |
      | R      | 1     |
      | Ha     |       |
      | SII    |       |
      | OIII   |       |
    When I close the suggestion
    Then the framing view shows no suggestion

  Scenario: Without exposure-model in rp's catalog the view has no such button
    Given a running rp orchestrator without exposure-model, whose wheel holds "L, R"
    And I have added the pending target "M 31"
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    Then the framing view offers no Suggest exposures

  Scenario: Each filter's card names its share, its goals and what they rest on, and nothing is stored
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R, Ha, SII, OIII"
    And I have added the pending target "M 31" with these goals:
      | filter | binning | exposure | frames |
      | L      | 1x1     | 5m       | 40     |
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    And I press Suggest exposures
    And I ask for "6h" in the ratio "L 4, R 1, Ha 1"
    Then the suggestions are headed "L · 4h 0m", "R · 1h 0m" and "Ha · 1h 0m"
    And the suggestion for "L" has the goal "4h L 1x1 · fallback sub 30s · High Gain Mode 16BIT · gain 56 · offset 30"
    And the suggestion for "L" has a goal for star cores
    And the suggestion for "L" says "typical" of its "sky", as an estimate
    And the suggestion for "L" says "swamp factor 14" of its "read noise"
    And the suggestion for "L" says "10 asked" of its "read noise"
    And the suggestion for "L" says "not known" of its "target"
    And the suggestion for "L" says "frames an hour" of its "overhead"
    And the suggestion for "L" gives reasons
    And the suggestion for "Ha" has no goal and says its mode and sub are the operator's to set
    And the stored goals of "m-31" are:
      | filter | binning | exposure | frames |
      | L      | 1x1     | 5m       | 40     |

  Scenario: Highlights and stars from the catalogue read as estimates
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R"
    And I have added the catalogue's "M 51" as a pending target
    And a BFF pointed at rp
    When I open the framing view for "m-51"
    And I press Suggest exposures
    And I ask for "4h" in the ratio "L 1"
    Then the suggestion for "L" says "of the well" of its "target", as an estimate
    And the suggestion for "L" says "from the catalogue" of its "stars", as an estimate

  Scenario: Applying puts the suggested goals in place of their filters' and keeps the others with their frames
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R, Ha, SII, OIII"
    And I have added the pending target "M 31" with these goals:
      | filter | binning | exposure | frames | readout mode         | gain | offset |
      | Ha     | 1x1     | 5m       | 20     |                      |      |        |
      | L      | 1x1     | 1m       | 60     | High Gain Mode 16BIT | 56   | 30     |
      | L      | 1x1     | 5m       | 40     |                      |      |        |
    And the data directory holds 6 frames of "m-31" in filter "Ha" binning "1x1" exposing "5m"
    And the data directory holds 3 frames of "m-31" in filter "L" binning "1x1" exposing "5m"
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    And I press Suggest exposures
    And I ask for "5h" in the ratio "L 4, R 1"
    Then the suggestion lists the target's goals:
      | goal                                                       | kept | frames         | if dropped                                    |
      | 20 × 5m Ha 1x1                                             | yes  | 6 frames taken | counting toward no suggested goal             |
      | 60 × 1m L 1x1 · High Gain Mode 16BIT · gain 56 · offset 30 | no   |                |                                               |
      | 40 × 5m L 1x1                                              | no   | 3 frames taken | counting where taken at the suggested settings |
    When I apply the suggested goals
    Then the suggestion says the goals are saved
    And the stored goals of "m-31", star cores aside, are:
      | filter | binning | exposure | frames | integration | fallback sub | readout mode         | gain | offset |
      | Ha     | 1x1     | 5m       | 20     |             |              |                      |      |        |
      | L      | 1x1     |          |        | 4h          | 30s          | High Gain Mode 16BIT | 56   | 30     |
      | R      | 1x1     |          |        | 1h          | 1m           | High Gain Mode 16BIT | 56   | 30     |
    When I open the review page for "m-31"
    Then the goals editor's chips are for "Ha, L, L, R, R"
    When I open goal 2
    Then goal 2's integration is a text input showing "4h"

  Scenario: rp's refusal of a goal kept beside one that counts its frames leaves the suggestion to choose from again
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R"
    And I have added the pending target "M 31" with these goals:
      | filter | binning | integration | fallback sub |
      | L      | 1x1     | 2h          | 1m           |
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    And I press Suggest exposures
    And I ask for "5h" in the ratio "L 1"
    And I keep the target's goal 1
    And I apply the suggested goals
    Then the suggestion says rp refused the goals, mentioning "overlap"
    And the stored goals of "m-31" are:
      | filter | binning | integration | fallback sub |
      | L      | 1x1     | 2h          | 1m           |
    When I drop the target's goal 1
    And I apply the suggested goals
    Then the suggestion says the goals are saved

  Scenario: A file naming pattern without the settings' tokens is rp's refusal in the panel
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R" and whose file naming pattern is "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}"
    And I have added the pending target "M 31"
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    And I press Suggest exposures
    And I ask for "5h" in the ratio "L 1"
    And I apply the suggested goals
    Then the suggestion says rp refused the goals, mentioning "file_naming_pattern"

  Scenario: Goals saved elsewhere since the suggestion are not overwritten
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R"
    And I have added the pending target "M 31"
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    And I press Suggest exposures
    And I ask for "5h" in the ratio "L 1"
    And "m-31" is given these goals elsewhere:
      | filter | binning | exposure | frames |
      | R      | 1x1     | 2m       | 30     |
    And I apply the suggested goals
    Then the suggestion says the target's goals changed
    And the stored goals of "m-31" are:
      | filter | binning | exposure | frames |
      | R      | 1x1     | 2m       | 30     |

  Scenario: A ratio with no parts is asked for again before anything is asked of the provider
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R"
    And I have added the pending target "M 31"
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    And I press Suggest exposures
    And I ask for "5h" in the ratio "L 0"
    Then there is no suggestion, only "Give at least one filter a part"
    When I ask for "five hours" in the ratio "L 1"
    Then there is no suggestion, only "is not a duration"

  Scenario: A camera with no measured mode says what measures it
    Given a running rp orchestrator with an exposure-model that has measured nothing registered, whose wheel holds "L, R"
    And I have added the pending target "M 31"
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    And I press Suggest exposures
    And I ask for "5h" in the ratio "L 1"
    Then there is no suggestion, only "camera 'main-cam' has no measured mode"
    And there is no suggestion, only "characterize_mode measures the camera's modes by day"

  Scenario: A mosaic is suggested for as a whole, each panel taking the total
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R"
    And I have added this target through rp's add_target:
      """
      {"display_name": "Veil", "ra_hours": 20.76, "dec_degrees": 30.9,
       "mosaic": {"train_id": "main", "columns": 2, "rows": 2, "overlap_percent": 15}}
      """
    And a BFF pointed at rp
    When I open the framing view for "veil"
    And I press Suggest exposures
    Then the suggestion's form asks for "Total integration, each panel"
    When I ask for "3h" in the ratio "L 1"
    Then the suggestion for "L" has the goal "3h L 1x1 · fallback sub 30s · High Gain Mode 16BIT · gain 56 · offset 30"
    When I apply the suggested goals
    Then the stored goals of "veil", star cores aside, are:
      | filter | binning | integration | fallback sub | readout mode         | gain | offset |
      | L      | 1x1     | 3h          | 30s          | High Gain Mode 16BIT | 56   | 30     |

  Scenario: A frame moved and not applied is told the suggestion is for the saved framing
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R"
    And I have added the pending target "M 31"
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    And I press Suggest exposures
    And I drag the frame by 100 by 50 image pixels
    And I ask for "5h" in the ratio "L 1"
    Then the suggestion says it is for the saved framing

  Scenario: A frame grown into a mosaic is suggested for as a single frame until it is applied, and then as each panel round its anchor
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R"
    And I have added the pending target "M 31"
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    And I press Suggest exposures
    Then the suggestion's form asks for "Total integration"
    When I press the framing's "+" handle on the right
    And I ask for "3h" in the ratio "L 1"
    Then the suggestion says it is for the saved framing
    When the readout answers
    And I press Apply
    Then the stored target "m-31" is the mosaic {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    When I open the framing view for "m-31"
    And I press Suggest exposures
    Then the suggestion's form asks for "Total integration, each panel"
    When I ask for "3h" in the ratio "L 1"
    Then the suggestion for "L" has the goal "3h L 1x1 · fallback sub 30s · High Gain Mode 16BIT · gain 56 · offset 30"
    When I apply the suggested goals
    Then the stored goals of "m-31", star cores aside, are:
      | filter | binning | integration | fallback sub | readout mode         | gain | offset |
      | L      | 1x1     | 3h          | 30s          | High Gain Mode 16BIT | 56   | 30     |

  @browser
  Scenario: In a real browser, a suggestion is asked for, read, applied over a goal and found in the goals editor
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R, Ha, SII, OIII"
    And I have added the pending target "M 31" with these goals:
      | filter | binning | exposure | frames |
      | L      | 1x1     | 5m       | 40     |
      | Ha     | 1x1     | 5m       | 20     |
    And a BFF pointed at rp
    When I open the framing view for "m-31" in a browser
    And I press Suggest exposures in the browser
    Then the browser's suggestion panel lies inside the window, over the view
    And the browser's suggestion panel covers the framing's Apply in windows 1280, 1024 and 820 pixels wide
    When I ask for "6h" in the browser, with 1 part of "Ha"
    Then the browser's suggestions are for "L, R, Ha"
    And the browser's goal 1 of the target reads "goes"
    When I press Keep on the target's goal 1 in the browser
    Then the browser's goal 1 of the target reads "stays"
    When I press Keep on the target's goal 1 in the browser
    And I press Apply these goals in the browser
    Then the browser's suggestion says the goals are saved, the framing view still there
    When I follow the browser's link to the goals editor
    Then the browser's goals editor holds chips for "L, L, Ha, R, R"
    And the stored goals of "m-31", star cores aside, are:
      | filter | binning | exposure | frames | integration | fallback sub | readout mode         | gain | offset |
      | L      | 1x1     |          |        | 4h          | 30s          | High Gain Mode 16BIT | 56   | 30     |
      | Ha     | 1x1     | 5m       | 20     |             |              |                      |      |        |
      | R      | 1x1     |          |        | 1h          | 1m           | High Gain Mode 16BIT | 56   | 30     |

  @browser
  Scenario: In a real browser, a connection lost while the suggestion is worked out says so and can be asked again
    Given a running rp orchestrator with exposure-model registered, whose wheel holds "L, R"
    And I have added the pending target "M 31" with these goals:
      | filter | binning | exposure | frames |
      | L      | 1x1     | 5m       | 40     |
    And a BFF pointed at rp
    When I open the framing view for "m-31" in a browser
    And I press Suggest exposures in the browser
    Then the browser's suggestion shows no lost connection
    When I ask for "6h" in the browser, with 1 part of "R"
    And the BFF stops while the browser's page is open
    And I press Apply these goals in the browser
    Then the browser's suggestion says the connection ended, "the goals may be saved or not"
    When I press Suggest in the browser
    Then the browser's suggestion says the connection ended, "Press Suggest again"
    And the browser's Suggest button can be pressed again
