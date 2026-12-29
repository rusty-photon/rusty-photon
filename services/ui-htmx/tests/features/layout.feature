@browser
Feature: Where a real browser engine lays the pages out
  These scenarios measure the boxes a real browser engine gives the page's
  elements, read in the page in CSS pixels, in a window of 1280 by 800
  unless a scenario sizes it otherwise.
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

  Scenario Outline: What is below the review page's sky stays where it is as the sky lands
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm showing the colour survey "<survey>"
    And a BFF pointed at rp and at the sky-survey-camera
    And the survey keeps its cutouts waiting
    When I open the review page for "m-31" in a browser, its sky still on its way
    And the survey answers its cutouts and the sky lands in the browser
    Then the browser lays Frame…, the goals card and Delete where they were under the sky's placeholder

    Examples: a caption of one line and of two
      | survey           |
      | P/DSS2           |
      | CDS/P/DSS2/color |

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
    And the data directory holds 5 frames of "m-31--p2" in filter "L" binning "1x1" exposing "1m"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    And I press Enter on the framing's "+" handle on the right in the browser
    Then the browser's bar shows the grid "2 × 1" beside Overlap
    When I press Apply in the browser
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

  Scenario: At the narrowest window a row lays its columns side by side in, its goals keep the room their lines need
    Given a running rp orchestrator whose rig offers the filters "Luminance, Ha, OIII", binnings up to 2 and the readout modes "PhotoGraphic DSO 16BIT, High Gain Mode 16BIT"
    And I have added the active target "North America and Pelican" with these goals:
      | filter    | binning | exposure | frames | readout mode         | gain | offset |
      | Luminance | 2x2     | 10m      | 300    | High Gain Mode 16BIT | 120  | 255    |
      | OIII      | 1x1     | 3m       | 30     |                      |      |        |
    And a BFF pointed at rp
    And I have added the active target "M 31" with these goals:
      | filter | binning | exposure | frames | readout mode | gain | offset |
      | Ha     | 1x1     | 5m       | 30     |              |      |        |
    When the browser's window is 1020 pixels wide
    And I open the targets page in a browser
    Then the browser lays each target row's thumbnail, target, goals and integration side by side inside the row, none over another
    And the browser lays every goal's words and camera settings inside its row's goals
    And the browser draws each goal's bar at least 60 pixels long
    And the browser starts every row's goals at one x, in line with the head's label
    And the browser leaves the column gap between each row's thumbnail and its target

  Scenario: Under 1000 pixels a row lays its goals across the row under its thumbnail and its target
    Given a running rp orchestrator whose rig offers the filters "Luminance, Ha, OIII", binnings up to 2 and the readout modes "PhotoGraphic DSO 16BIT, High Gain Mode 16BIT"
    And I have added the active target "North America and Pelican" with these goals:
      | filter    | binning | exposure | frames | readout mode         | gain | offset |
      | Luminance | 2x2     | 10m      | 300    | High Gain Mode 16BIT | 120  | 255    |
      | OIII      | 1x1     | 3m       | 30     |                      |      |        |
    And a BFF pointed at rp
    When the browser's window is 950 pixels wide
    And I open the targets page in a browser
    Then the browser lays each target row's goals under its thumbnail and its target, across the row, and its integration beside the target

  # The readout mode's words start with no letter, so its chip writes it
  # whole: "16BIT 2CMS 4K g120 o255" beside "0/10000 × 10m 2x2" needs more
  # than the row's width at 500 pixels on one line.
  Scenario: Under 560 pixels a goal line's camera settings take a line of their own, inside its row
    Given a running rp orchestrator whose rig offers the filters "Luminance, Ha, OIII", binnings up to 2 and the readout modes "16BIT 2CMS 4K, High Gain Mode 16BIT"
    And I have added the active target "North America and Pelican" with these goals:
      | filter    | binning | exposure | frames | readout mode  | gain | offset |
      | Luminance | 2x2     | 10m      | 10000  | 16BIT 2CMS 4K | 120  | 255    |
    And a BFF pointed at rp
    When the browser's window is 500 pixels wide
    And I open the targets page in a browser
    Then the browser lays every goal's words and camera settings inside its row's goals
    And the browser lays each goal's camera settings under its words
