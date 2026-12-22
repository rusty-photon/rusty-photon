Feature: The goals editor
  The review page shows each acquisition goal at rest as a chip: its
  filter, its count and exposure, the camera setting it names,
  abbreviated, and its progress as rp's good frames against the count on
  the page. Pressing a chip opens it in place as its editor row, and the
  row's Done closes it back into a chip; the BFF draws both from the same
  fields, so nothing is lost either way. The row shows every field of the
  goal, its readout mode, gain and offset included, and offers a menu
  wherever rp names the choices: the filter roster, the binnings the
  rig's cameras take, the cameras' readout modes, the exposures the
  store's goals use with Other… for a typed duration, and Settings in
  use, whose choice of a combination the store's goals use fills the
  three camera settings. Done keeps an edit on the page and only Save
  writes it, so a chip that differs from the goal rp holds is marked not
  saved, one rp holds none of new, not saved, and the goals card says
  Unsaved changes, with a Save of its own, while the goals on the page
  differ from rp's, an edit in an open row counted as soon as it is
  typed or chosen. Each goal's fields are named by its key, so a save of
  resting chips and open rows writes the whole goal set. The review
  header sums, over the goals, the integration taken against the
  integration planned.

  Background:
    Given a running rp orchestrator whose rig offers the filters "L, Ha, OIII", binnings up to 2 and the readout modes "PhotoGraphic DSO 16BIT, High Gain Mode 16BIT"
    And I have added the active target "NGC 7000" with these goals:
      | filter | binning | exposure | frames | readout mode           | gain | offset |
      | Ha     | 1x1     | 10m      | 30     | PhotoGraphic DSO 16BIT | 30   | 30     |
      | OIII   | 1x1     | 3m       | 30     |                        |      |        |
    And I have added the pending target "M 82" with these goals:
      | filter | binning | exposure | frames | readout mode         | gain | offset |
      | L      | 1x1     | 1m       | 100    |                      |      |        |
      | Ha     | 1x1     | 5m       | 20     | High Gain Mode 16BIT | 56   |        |

  Scenario: Each goal rests as a chip showing its progress
    Given the data directory holds 3 frames of "m-82" in filter "L" binning "1x1" exposing "1m"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    Then the goal chips read:
      | goal       | camera  | progress | mark |
      | L 100 × 1m |         | 3/100    |      |
      | Ha 20 × 5m | HGM g56 | 0/20     |      |
    And the goals card shows no unsaved changes
    And the review header reads "3m of 3h 20m taken"

  Scenario: A chip opens into its editor row and closes back unchanged
    Given the data directory holds 3 frames of "m-82" in filter "L" binning "1x1" exposing "1m"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I open goal 1
    Then goal 1 is open as its editor row
    When I press Done on goal 1
    Then goal 1 rests as a chip carrying the fields it opened with
    And the goal chips read:
      | goal       | camera  | progress | mark |
      | L 100 × 1m |         | 3/100    |      |
      | Ha 20 × 5m | HGM g56 | 0/20     |      |
    And the goals card shows no unsaved changes

  Scenario: A count changed and closed shows the frames taken against the new count until Save writes it
    Given the data directory holds 3 frames of "m-82" in filter "L" binning "1x1" exposing "1m"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I open goal 1
    And I type "120" into goal 1's frames
    And I press Done on goal 1
    Then the goal chips read:
      | goal       | camera  | progress | mark      |
      | L 120 × 1m |         | 3/120    | not saved |
      | Ha 20 × 5m | HGM g56 | 0/20     |           |
    And the goals card says "Unsaved changes · 1 changed"
    When I press Save in the goals card
    Then the review page confirms the save
    And the stored goals of "m-82" are:
      | filter | binning | exposure | frames | readout mode         | gain | offset |
      | L      | 1x1     | 1m       | 120    |                      |      |        |
      | Ha     | 1x1     | 5m       | 20     | High Gain Mode 16BIT | 56   |        |
    And the goal chips read:
      | goal       | camera  | progress | mark |
      | L 120 × 1m |         | 3/120    |      |
      | Ha 20 × 5m | HGM g56 | 0/20     |      |
    And the goals card shows no unsaved changes

  Scenario: An edit in an open row shows in the goals card before Done
    Given a BFF pointed at rp
    When I open the review page for "m-82"
    And I open goal 1
    And I type "120" into goal 1's frames
    Then goal 1 is open as its editor row
    And the goals card says "Unsaved changes · 1 changed"
    When I type "100" into goal 1's frames
    Then the goals card shows no unsaved changes
    When I choose "2x2" in goal 1's binning menu
    Then the goals card says "Unsaved changes · 1 changed"

  Scenario: A goal whose exposure changed shows no progress until it is saved
    Given the data directory holds 3 frames of "m-82" in filter "L" binning "1x1" exposing "1m"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I open goal 1
    And I choose "3m" in goal 1's exposure menu
    And I press Done on goal 1
    Then the goal chips read:
      | goal       | camera  | progress | mark      |
      | L 100 × 3m |         |          | not saved |
      | Ha 20 × 5m | HGM g56 | 0/20     |           |
    And the goals card says "Unsaved changes · 1 changed"

  Scenario: A goal added and closed is marked new until it is saved
    Given a BFF pointed at rp
    When I open the review page for "m-82"
    And I add a goal
    And I choose "OIII" in goal 3's filter menu
    And I choose "3m" in goal 3's exposure menu
    And I type "10" into goal 3's frames
    And I press Done on goal 3
    Then the goal chips read:
      | goal        | camera  | progress | mark           |
      | L 100 × 1m  |         | 0/100    |                |
      | Ha 20 × 5m  | HGM g56 | 0/20     |                |
      | OIII 10 × 3m |        |          | new, not saved |
    And the goals card says "Unsaved changes · 1 new"

  Scenario: A goal removed shows in the goals card until a save writes the rest
    Given a BFF pointed at rp
    When I open the review page for "m-82"
    And I open goal 1
    And I press Remove on goal 1
    Then the goal chips read:
      | goal       | camera  | progress | mark |
      | Ha 20 × 5m | HGM g56 | 0/20     |      |
    And the goals card says "Unsaved changes · 1 removed"
    When I press Save in the goals card
    Then the review page confirms the save
    And the stored goals of "m-82" are:
      | filter | binning | exposure | frames | readout mode         | gain | offset |
      | Ha     | 1x1     | 5m       | 20     | High Gain Mode 16BIT | 56   |        |
    And the goals card shows no unsaved changes

  Scenario: The editor row offers the rig's filters, binnings and readout modes and the store's exposures and camera settings
    Given a BFF pointed at rp
    When I open the review page for "m-82"
    And I open goal 2
    Then goal 2's filter menu offers, with "Ha" chosen:
      | L    |
      | Ha   |
      | OIII |
    And goal 2's exposure menu offers, with "5m" chosen:
      | 1m     |
      | 3m     |
      | 5m     |
      | 10m    |
      | Other… |
    And goal 2's binning menu offers, with "1x1" chosen:
      | 1x1 |
      | 2x2 |
    And goal 2's readout-mode menu offers, with "High Gain Mode 16BIT" chosen:
      | camera's mode          |
      | PhotoGraphic DSO 16BIT |
      | High Gain Mode 16BIT   |
    And goal 2's gain is a text input showing "56"
    And goal 2's offset is a text input showing ""
    And goal 2's settings-in-use menu offers, with "choose to fill…" chosen:
      | choose to fill…                              |
      | camera's own settings                        |
      | High Gain Mode 16BIT · gain 56               |
      | PhotoGraphic DSO 16BIT · gain 30 · offset 30 |

  Scenario: Other… swaps the exposure menu for a typed duration
    Given a BFF pointed at rp
    When I open the review page for "m-82"
    And I open goal 1
    And I choose "Other…" in goal 1's exposure menu
    Then goal 1's exposure is a text input showing ""
    And goal 1's frames is a text input showing "100"

  Scenario: A choice in Settings in use fills the goal's three camera settings
    Given a BFF pointed at rp
    When I open the review page for "m-82"
    And I open goal 2
    And I choose "PhotoGraphic DSO 16BIT · gain 30 · offset 30" in goal 2's settings-in-use menu
    Then goal 2's readout-mode menu has "PhotoGraphic DSO 16BIT" chosen
    And goal 2's gain is a text input showing "30"
    And goal 2's offset is a text input showing "30"
    And goal 2's settings-in-use menu has "choose to fill…" chosen

  Scenario: A gain and offset typed into the row are stored
    Given a BFF pointed at rp
    When I open the review page for "m-82"
    And I open goal 2
    And I type "60" into goal 2's gain
    And I type "10" into goal 2's offset
    And I save the review form
    Then the review page confirms the save
    And the stored goals of "m-82" are:
      | filter | binning | exposure | frames | readout mode         | gain | offset |
      | L      | 1x1     | 1m       | 100    |                      |      |        |
      | Ha     | 1x1     | 5m       | 20     | High Gain Mode 16BIT | 60   | 10     |

  Scenario: A save of resting chips and open rows writes the whole goal set
    Given a BFF pointed at rp
    When I open the review page for "m-82"
    And I open goal 2
    And I choose "10m" in goal 2's exposure menu
    And I add a goal
    And I choose "OIII" in goal 3's filter menu
    And I choose "Other…" in goal 3's exposure menu
    And I type "2m" into goal 3's exposure
    And I type "15" into goal 3's frames
    And I choose "2x2" in goal 3's binning menu
    And I choose "PhotoGraphic DSO 16BIT · gain 30 · offset 30" in goal 3's settings-in-use menu
    And I save the review form
    Then the review page confirms the save
    And the stored goals of "m-82" are:
      | filter | binning | exposure | frames | readout mode           | gain | offset |
      | L      | 1x1     | 1m       | 100    |                        |      |        |
      | Ha     | 1x1     | 10m      | 20     | High Gain Mode 16BIT   | 56   |        |
      | OIII   | 2x2     | 2m       | 15     | PhotoGraphic DSO 16BIT | 30   | 30     |

  # rp refuses a binning larger than every imaging camera takes when a
  # goal is written, so a stale one arises only when the camera changes
  # after: here rp restarts with the camera's largest binning recorded
  # smaller.
  Scenario: A goal binning the rig's camera no longer takes stays chosen and is flagged
    Given I have added the pending target "M 101" with these goals:
      | filter | binning | exposure | frames | readout mode | gain | offset |
      | OIII   | 2x2     | 3m       | 10     |              |      |        |
    And rp restarts with its imaging camera taking binnings up to 1
    And a BFF pointed at rp
    When I open the review page for "m-101"
    Then goal 1 is flagged "not a binning of the rig's cameras"
    When I open goal 1
    Then goal 1's binning menu offers, with "2x2" chosen:
      | 1x1 |
      | 2x2 |
    And goal 1 is flagged "not a binning of the rig's cameras"
    When I open the targets page
    Then the goal flag for "m-101" mentions "not a binning of the rig's cameras"

  @browser
  Scenario: In a real browser, Unsaved changes follows an edit typed into an open row, Done marks a changed count, Settings in use fills a row, and the banner follows every swap until Save
    Given the data directory holds 3 frames of "m-82" in filter "L" binning "1x1" exposing "1m"
    And a BFF pointed at rp
    When I open the review page for "m-82" in a browser
    And I open goal 1 in the browser
    And I type "120" into goal 1's frames in the browser
    Then the browser's goals card says "Unsaved changes · 1 changed"
    When I press Done on goal 1 in the browser
    Then the browser's goal 1 reads "3/120" marked "not saved"
    And the browser's goals card says "Unsaved changes · 1 changed"
    When I open goal 2 in the browser
    And I choose "PhotoGraphic DSO 16BIT · gain 30 · offset 30" in goal 2's settings-in-use menu in the browser
    Then the browser's goal 2 shows gain "30"
    And the browser's goal 2 shows readout-mode "PhotoGraphic DSO 16BIT"
    And the browser's goals card says "Unsaved changes · 2 changed"
    When I press Remove on goal 2 in the browser
    Then the browser's goals card says "Unsaved changes · 1 changed · 1 removed"
    When I press Save in the browser's goals card
    Then the browser's review page says "Saved."
    And the browser's goals card shows no unsaved changes
    And the stored goals of "m-82" are:
      | filter | binning | exposure | frames | readout mode | gain | offset |
      | L      | 1x1     | 1m       | 120    |              |      |        |
