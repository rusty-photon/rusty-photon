Feature: Targets inbox
  /targets is the operator surface for rp's target store: pending (paused)
  targets — typically planetarium imports — await review in the inbox,
  active targets sit in the roster section, and the per-target review page
  edits display name, notes, the framing position angle, and the
  acquisition goals, then activates the target into the planner's rotation
  or discards it. Target CRUD is MCP-only on rp, so every read and write
  here rides rp's target tools over a per-request rp-mcp-client session;
  the filter roster and train position-angle defaults join in from rp's
  config. The position-angle field keeps "inherit the train default"
  (blank) and "explicit 0 north-up" distinguishable: blank submits an
  explicit null (clear back to inherit), "0" submits the number 0.0.
  Each goal carries its optional camera settings (readout mode, gain,
  offset), since set_goals replaces the whole goal set; a blank setting
  is left out of the goal, and a gain or offset that is not an integer
  is a field error the page reports without writing. The goals editor's
  chips and menus are goals_editor.feature's.

  The list shows each target at a glance: a thumbnail of the imaging
  train's frame, or a mosaic's panels, at the angle the train frames it
  at, over the survey image once its row comes into view where a survey
  camera is configured; its status (New, Paused, Complete); a line per goal with its
  filter's colour, a bar of its frames against its count and the goal in
  its chip's words; and the integration taken against the integration
  planned beside a ring of the share taken. The head counts the targets
  and sums the active targets' integration.

  Scenario: A pending import awaits review with its provenance shown
    Given a running rp orchestrator with an empty roster
    And a planetarium import is pending at RA 2.0 hours Dec -10.5 degrees from client "couch-ipad"
    And a BFF pointed at rp
    When I open the targets page
    Then the inbox section lists 1 pending target
    And the pending row provenance mentions "Imported via planetarium-bridge from couch-ipad at "
    And the pending row provenance mentions "added by planetarium-bridge"
    And the pending row shows position angle "inherit"

  Scenario: Active targets sit in the roster section, not the inbox
    Given a running rp orchestrator with an empty roster
    And I have added the active target "M 81"
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the targets page
    Then the inbox section lists 1 pending target
    And the inbox section contains "M 82"
    And the active section contains "M 81"
    And the active row for "m-81" offers no discard button

  Scenario: An empty store points the operator at the import path
    Given a running rp orchestrator with an empty roster
    And a BFF pointed at rp
    When I open the targets page
    Then the targets empty state mentions "Align"
    And the rendered output matches the "targets_empty" snapshot

  Scenario: Each goal's line shows its frames against its count in its filter's colour, and its chip's words
    Given a running rp orchestrator whose rig offers the filters "L, Ha, OIII", binnings up to 2 and the readout modes "PhotoGraphic DSO 16BIT, High Gain Mode 16BIT"
    And I have added the active target "NGC 7000" with these goals:
      | filter | binning | exposure | frames | readout mode         | gain | offset |
      | Ha     | 1x1     | 10m      | 30     | High Gain Mode 16BIT | 56   | 30     |
      | OIII   | 2x2     | 3m       | 30     |                      |      |        |
      | L      | 1x1     | 1m       | 4      |                      |      |        |
    And the data directory holds 12 frames of "ngc-7000" in filter "OIII" binning "2x2" exposing "3m"
    And the data directory holds 5 frames of "ngc-7000" in filter "L" binning "1x1" exposing "1m"
    And a BFF pointed at rp
    When I open the targets page
    Then the goal lines of "ngc-7000" read:
      | colour | filter | frames         | bar      | met | camera      | title                                                         |
      | ha     | Ha     | 0/30 × 10m     | 0 of 30  |     | HGM g56 o30 | 30 × 10m Ha 1x1 · High Gain Mode 16BIT · gain 56 · offset 30 |
      | oiii   | OIII   | 12/30 × 3m 2x2 | 12 of 30 |     |             | 30 × 3m OIII 2x2                                              |
      | l      | L      | 5/4 × 1m       | 4 of 4   | yes |             | 4 × 1m L 1x1                                                  |
    And the integration of "ngc-7000" reads "40m of 6h 34m" beside a ring at 10 %

  Scenario: A row says whether its target is new, paused or complete, and the head sums the active targets' integration
    Given a running rp orchestrator whose rig offers the filters "L, Ha, OIII", binnings up to 2 and the readout modes "PhotoGraphic DSO 16BIT, High Gain Mode 16BIT"
    And I have added the pending target "M 82" with these goals:
      | filter | binning | exposure | frames | readout mode | gain | offset |
      | L      | 1x1     | 1m       | 100    |              |      |        |
    And I have added the pending target "M 101" with these goals:
      | filter | binning | exposure | frames | readout mode | gain | offset |
      | L      | 1x1     | 1m       | 50     |              |      |        |
    And I have added the active target "M 45" with these goals:
      | filter | binning | exposure | frames | readout mode | gain | offset |
      | L      | 1x1     | 2m       | 3      |              |      |        |
    And I have added the active target "M 81" with these goals:
      | filter | binning | exposure | frames | readout mode | gain | offset |
      | L      | 1x1     | 3m       | 10     |              |      |        |
    And the data directory holds 3 frames of "m-101" in filter "L" binning "1x1" exposing "1m"
    And the data directory holds 3 frames of "m-45" in filter "L" binning "1x1" exposing "2m"
    And a BFF pointed at rp
    When I open the targets page
    Then the row of "m-82" reads the status "New"
    And the row of "m-101" reads the status "Paused"
    And the row of "m-45" reads the status "Complete"
    And the row of "m-81" reads no status
    And the integration of "m-82" reads "1h 40m planned" with no ring
    And the integration of "m-101" reads "3m of 50m" beside a ring at 6 %
    And the integration of "m-45" reads "6m of 6m" beside a complete ring
    And the integration of "m-81" reads "30m planned" with no ring
    And the targets head reads "2 active · 2 to review · 6m of 36m taken · times in UTC"

  Scenario: A row's thumbnail draws the imaging train's frame at the angle the train frames the target at, and a mosaic's panels under its grid
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 82"
    And I have added this target through rp's add_target:
      """
      {"display_name": "M 31", "ra_hours": 0.7, "dec_degrees": 41.25, "active": true,
       "mosaic": {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15}}
      """
    And a BFF pointed at rp
    When I open the targets page
    Then the thumbnail of "m-82" draws the frame of "main" at 351.5 degrees
    And the thumbnail of "m-31" draws 2 panels of "main" at 351.5 degrees under the grid "2 × 1"
    And each thumbnail shows its whole drawing at 3 : 2
    And no thumbnail asks for a survey image

  Scenario: With a survey camera, a row's thumbnail asks for itself once its row is in view, and the answer draws the frame over its part of the survey image
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the targets page
    Then the thumbnail of "m-31" draws the frame of "main" at 351.5 degrees
    And the thumbnail of "m-31" asks for itself over the survey image from "/targets/m-31/thumbnail" once its row comes into view
    And the thumbnail of "m-31" asks in turn with the others, as "closest #targets-page:queue all" queues it
    When the list asks for the thumbnail of "m-31"
    Then the thumbnail answer draws the frame of "main" at 351.5 degrees over its part of the survey image

  Scenario: A colour survey's part of a row's thumbnail is drawn in colour
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm showing the colour survey "CDS/P/DSS2/color"
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the targets page
    And the list asks for the thumbnail of "m-31"
    Then the thumbnail answer draws the frame of "main" at 351.5 degrees over its part of the survey image
    And the thumbnail's survey image is the colour of the stub's cutout

  Scenario: A survey frame the list's thumbnail took serves the review page's sky without a second exposure
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And I have added the pending target "M 82"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the targets page
    And the list asks for the thumbnail of "m-31"
    And I open the targets page
    And the list asks for the thumbnail of "m-82"
    Then the sky-survey-camera is pointed at RA 82.5 degrees Dec 10.0 degrees at rotation 0.0
    When I open the review page for "m-31"
    And the review page loads its sky
    Then the sky shows the survey image of 1200 by 800 pixels
    And the sky-survey-camera is pointed at RA 82.5 degrees Dec 10.0 degrees at rotation 0.0

  Scenario: A thumbnail whose survey image cannot be had swaps nothing, so the row keeps its plain field
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a BFF pointed at rp and at a survey camera nothing answers at
    When I open the targets page
    And the list asks for the thumbnail of "m-31"
    Then the thumbnail answer swaps nothing

  @browser
  Scenario: In a real browser, each row's thumbnail, asking in turn, turns to its part of the survey image once its row is in view
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And I have added the pending target "M 82"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the targets page in a browser
    Then the browser shows the thumbnail of "m-31" over its part of the survey image
    And the browser shows the thumbnail of "m-82" over its part of the survey image

  Scenario: A row's thumbnail marks the target's centre alone where rp does not know the train's field
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera whose geometry is not recorded
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the targets page
    Then the thumbnail of "m-82" draws no frame, only the target's mark

  Scenario: The review page for an unknown slug says there is no such target
    Given a running rp orchestrator with an empty roster
    And a BFF pointed at rp
    When I open the review page for "no-such-target"
    Then the page shows an error banner mentioning "no target"

  Scenario: The review form of an inheriting target shows a blank angle and the train default
    Given a running rp orchestrator with an imaging train whose default position angle is 254.0
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    Then the position angle field is blank
    And the position angle hint mentions "main: 254.0"

  Scenario: Saving a zero angle stores an explicit north-up, not inherit
    Given a running rp orchestrator with an empty roster
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I save the review form with position angle "0"
    Then the stored position angle of "m-82" is 0.0
    And the position angle field shows "0"

  Scenario: Clearing the angle field returns the target to inherit
    Given a running rp orchestrator with an empty roster
    And I have added the pending target "M 82" with position angle 121.25
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I save the review form with position angle ""
    Then the stored position angle of "m-82" is cleared
    And the position angle field is blank

  Scenario: A non-numeric angle re-renders the form with the input preserved
    Given a running rp orchestrator with an empty roster
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I save the review form with position angle "north"
    Then the position angle field has an error mentioning "not a number"
    And the position angle field shows "north"
    And the stored position angle of "m-82" is cleared

  Scenario: An out-of-range angle surfaces rp's own domain error on the field
    Given a running rp orchestrator with an empty roster
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I save the review form with position angle "360"
    Then the position angle field has an error mentioning "below 360"
    And the position angle field shows "360"
    And the stored position angle of "m-82" is cleared

  Scenario: Editing goals replaces the plan
    Given a running rp orchestrator with an empty roster
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I save the review form with a goal of 12 frames in filter "Ha" binning "1x1" exposing "5m"
    Then the stored goals of "m-82" have 1 entry
    And the stored goal 0 of "m-82" wants 12 frames in filter "Ha"
    And the review page lists a goal mentioning "Ha"

  # rp counts a goal's frames by the settings their names carry, so it
  # accepts a goal naming a readout mode, gain or offset only when its
  # file naming pattern carries that setting's token.
  Scenario: A goal's readout mode, gain and offset are stored and rendered back
    Given a running rp orchestrator whose file naming pattern is "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}_{gain}_{offset}"
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I save the review form with this goal:
      | filter | binning | exposure | frames | readout mode         | gain | offset |
      | Ha     | 1x1     | 5m       | 5      | High Gain Mode 16BIT | 30   | 30     |
    Then the stored goal 0 of "m-82" names readout mode "High Gain Mode 16BIT", gain 30 and offset 30
    And the goal editor shows readout mode "High Gain Mode 16BIT", gain "30" and offset "30"
    When I open the targets page
    Then the goal lines of "m-82" read:
      | colour | filter | frames   | bar     | met | camera      | title                                                       |
      | ha     | Ha     | 0/5 × 5m | 0 of 5  |     | HGM g30 o30 | 5 × 5m Ha 1x1 · High Gain Mode 16BIT · gain 30 · offset 30 |

  Scenario: A goal naming a setting rp's file naming pattern cannot carry is refused with the input preserved
    Given a running rp orchestrator whose file naming pattern is "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}"
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I save the review form with this goal:
      | filter | binning | exposure | frames | readout mode | gain | offset |
      | Ha     | 1x1     | 5m       | 5      |              | 30   |        |
    Then the page shows an error banner mentioning "goals were not"
    And the goal editor shows readout mode "", gain "30" and offset ""
    And the store holds no goals for "m-82"

  Scenario: A non-integer gain re-renders the form with the input preserved
    Given a running rp orchestrator with an empty roster
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I save the review form with this goal:
      | filter | binning | exposure | frames | readout mode | gain | offset |
      | Ha     | 1x1     | 5m       | 5      |              | high | 30     |
    Then the goal gain field has an error mentioning "not a whole number"
    And the goal editor shows readout mode "", gain "high" and offset "30"
    And the store holds no goals for "m-82"

  # rp records each camera's readout modes in its configuration as the
  # camera connects; the camera here is never reached, so its configured
  # list is the one rp names.
  Scenario: The goals editor offers the readout modes the rig's camera lists
    Given a running rp orchestrator whose imaging camera lists the readout modes "Normal, High Gain"
    And I have added the pending target "M 82" with a goal in filter "Ha" and readout mode "High Gain"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I open goal 1
    Then the goal readout-mode menu offers the blank entry and then "Normal, High Gain"
    And the goal readout-mode menu has "High Gain" chosen
    And no goal flag is rendered

  Scenario: A goal readout mode the rig's camera no longer lists stays chosen and is flagged
    Given a running rp orchestrator whose imaging camera lists the readout modes "Normal, High Gain"
    And I have added the pending target "M 82" with a goal in filter "Ha" and readout mode "High Gain"
    And rp restarts with its imaging camera listing only the readout modes "Normal"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    Then the goal editor flags a goal "not a readout mode of the rig's cameras"
    When I open goal 1
    Then the goal readout-mode menu offers the blank entry and then "Normal, High Gain"
    And the goal readout-mode menu has "High Gain" chosen
    And the goal editor flags a goal "not a readout mode of the rig's cameras"
    When I open the targets page
    Then the goal flag for "m-82" mentions "not a readout mode of the rig's cameras"

  Scenario: A goal filter missing from the rig's roster is flagged
    Given a running rp orchestrator whose filter roster is "Ha" and "OIII"
    And I have added the pending target "M 82" with a goal in filter "Ha"
    And rp restarts with a filter roster of only "OIII"
    And a BFF pointed at rp
    When I open the targets page
    Then the goal flag for "m-82" mentions "not in the rig's filter roster"

  Scenario: A goal filter present in the rig's roster is not flagged
    Given a running rp orchestrator whose filter roster is "Ha" and "OIII"
    And I have added the pending target "M 82" with a goal in filter "Ha"
    And a BFF pointed at rp
    When I open the targets page
    Then no goal flag is rendered

  Scenario: Activating a pending target moves it into the active roster
    Given a running rp orchestrator with an empty roster
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the targets page
    And I press the activate button of "m-82"
    Then the stored target "m-82" is active
    When I open the targets page
    Then the active section contains "M 82"

  Scenario: Pausing an active target returns it to the inbox
    Given a running rp orchestrator with an empty roster
    And I have added the active target "M 81"
    And a BFF pointed at rp
    When I open the targets page
    And I press the pause button of "m-81"
    Then the stored target "m-81" is paused
    When I open the targets page
    Then the inbox section contains "M 81"

  Scenario: Discarding a pending target removes it from the store
    Given a running rp orchestrator with an empty roster
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the targets page
    And I press the discard button of "m-82"
    Then the store no longer holds "m-82"

  # The target tools are ungated (rp.md § Safety → In-Flight Tool Calls),
  # so an unreachable rp is an outage, never a safety refusal in disguise.
  Scenario: The unavailable card names the outage
    Given a BFF pointed at an unreachable rp
    When I open the targets page
    Then the targets unavailable card mentions "down or unreachable"
    And the targets unavailable card offers a retry link
