@browser
Feature: Where a real browser engine lays the pages out
  These scenarios measure the boxes a real browser engine gives the page's
  elements, read in the page in CSS pixels, in a window of 1280 by 800.
  Every engine gets the same markup and stylesheet, yet CSS leaves some
  layout to the engine: a box that forms its own formatting context beside
  a full-width float, as the goals card's flex container does beside its
  floated legend, may go below the float or beside it at no width, and
  WebKit puts it beside. So each engine the scheduled jobs drive runs
  these, and a step that fails names the engine, the box and the box it
  fell out of.

  Scenario: The goal chips and an opened editor row lie inside the Acquisition goals card
    Given a running rp orchestrator whose rig offers the filters "L, Ha, OIII", binnings up to 2 and the readout modes "PhotoGraphic DSO 16BIT, High Gain Mode 16BIT"
    And I have added the pending target "M 82" with these goals:
      | filter | binning | exposure | frames | readout mode         | gain | offset |
      | L      | 1x1     | 1m       | 100    |                      |      |        |
      | Ha     | 1x1     | 5m       | 20     | High Gain Mode 16BIT | 56   |        |
    And a BFF pointed at rp
    When I open the review page for "m-82" in a browser
    Then the browser lays every goal chip inside the Acquisition goals card
    When I open goal 1 in the browser
    Then the browser lays goal 1's editor row inside the Acquisition goals card

  Scenario: The framing view's bar and drawing fill the window, and the readout shows on the drawing
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    Then the browser lays the framing bar across the top of the window
    And the browser lays the framing drawing below the bar, filling the rest of the window
    And the browser shows the framing readout inside the drawing

  Scenario: A refusal in the framing bar's banner takes a line of its own across the bar, Save as a new target inside it
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And the data directory holds 62 frames of "m-31" in filter "L" binning "1x1" exposing "1m"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    And I press Enter on the framing's "+" handle on the right in the browser
    And I press Apply in the browser
    Then the browser lays the framing banner on a line of its own below the bar's controls, as wide as they reach
    And the browser lays Save as a new target inside the framing banner, clear of Cancel and Apply
    And the browser lays the framing drawing below the bar, filling the rest of the window

  Scenario: A row of the targets list lays its thumbnail, its target, its goals and its integration side by side, none over another
    Given a running rp orchestrator whose rig offers the filters "L, Ha, OIII", binnings up to 2 and the readout modes "PhotoGraphic DSO 16BIT, High Gain Mode 16BIT"
    And I have added the active target "NGC 7000" with these goals:
      | filter | binning | exposure | frames | readout mode         | gain | offset |
      | Ha     | 1x1     | 10m      | 30     | High Gain Mode 16BIT | 56   | 30     |
      | OIII   | 1x1     | 3m       | 30     |                      |      |        |
    And I have added the pending target "M 82" with these goals:
      | filter | binning | exposure | frames | readout mode | gain | offset |
      | L      | 1x1     | 1m       | 100    |              |      |        |
    And the data directory holds 12 frames of "ngc-7000" in filter "OIII" binning "1x1" exposing "3m"
    And a BFF pointed at rp
    When I open the targets page in a browser
    Then the browser lays each target row's thumbnail, target, goals and integration side by side inside the row, none over another
    And the browser draws each goal's bar at least 80 pixels long
