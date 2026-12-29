Feature: Navigation and the browser's history
  The browser's history follows the pages, so Back goes where the operator
  expects it to. Going down (a tab, Review, Frame…) is a link and adds an
  entry. Going up returns to the page a page was opened from: the framing
  view's Cancel, its Apply once rp has saved the framing, the review page's
  Delete once rp has deleted the target, and an error card's Back to
  targets. It goes back one entry when the entry before is that page, and
  otherwise replaces the current entry with it, so the page left is never
  in the history; a tab's first entry has no entry before it. A banner that
  says something once leaves the address that asked for it, so going back
  to its page says nothing. Save as a new target opens the new target's page in
  place of the framing view. A change that stays on its page (Save, the
  goals editor, Activate, Pause, Discard, the flat-training page's Delete)
  pushes no address, so Back never returns to an older state of the same
  page. Every HTML answer carries Cache-Control no-store, and nav.js, which
  every page loads, loads again a page the browser restores from its
  back/forward cache, so a page shown from the history is drawn from the
  rig's state as it is then.

  Scenario: Every page loads nav.js, and no HTML answer is stored
    Given a running rp orchestrator with an empty roster
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the targets page
    Then the answer carries "Cache-Control" "no-store"
    And the page loads the script "/assets/nav.js"
    When I open the review page for "m-82"
    Then the answer carries "Cache-Control" "no-store"
    And the page loads the script "/assets/nav.js"

  Scenario: The inbox's Activate, Pause and Discard swap the inbox in under its own address
    Given a running rp orchestrator with an empty roster
    And I have added the pending target "M 82"
    And I have added the active target "M 81"
    And a BFF pointed at rp
    When I open the targets page
    And I press the activate button of "m-82"
    Then the answer pushes no address
    And the answer carries "Cache-Control" "no-store"
    When I open the targets page
    And I press the pause button of "m-81"
    Then the answer pushes no address
    When I open the targets page
    And I press the discard button of "m-81"
    Then the answer pushes no address
    And the store no longer holds "m-81"

  Scenario: Pause and Activate on the review page draw its buttons again
    Given a running rp orchestrator with an empty roster
    And I have added the active target "M 81"
    And a BFF pointed at rp
    When I open the review page for "m-81"
    And I press Pause on the review page
    Then the stored target "m-81" is paused
    And the review page of "M 81" is shown
    And the review page offers Activate
    And the answer pushes no address
    When I press Activate on the review page
    Then the stored target "m-81" is active
    And the review page offers Pause

  Scenario: Delete on the review page goes up to the inbox
    Given a running rp orchestrator with an empty roster
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I open the review page for "m-82"
    And I press Delete on the review page
    Then the store no longer holds "m-82"
    And the answer goes up to "/targets"

  Scenario: The error card of a target rp does not hold links up to the inbox
    Given a running rp orchestrator with an empty roster
    And a BFF pointed at rp
    When I open the review page for "no-such-target"
    Then the page offers "Back to targets" up to "/targets"

  @browser
  Scenario: In a real browser, Cancel on the framing view goes back to the review page, and Back from there to the targets page
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the targets page in a browser
    And I follow Review of "m-31" in the browser
    And I follow Frame… in the browser
    And I press Cancel in the browser
    Then the browser is on "/targets/m-31"
    When I press the browser's Back
    Then the browser is on "/targets"

  @browser
  Scenario: In a real browser, Apply goes back to the review page, and Back from there to the targets page
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the targets page in a browser
    And I follow Review of "m-31" in the browser
    And I follow Frame… in the browser
    And I press Apply in the browser
    Then the browser is on "/targets/m-31"
    And the stored target "m-31" was last touched by "operator"
    When I press the browser's Back
    Then the browser is on "/targets"

  @browser
  Scenario: In a real browser, Delete on the review page goes back to the targets page, and Back from there to the page before it
    Given a running rp orchestrator with an empty roster
    And I have added the pending target "M 82"
    And a BFF pointed at rp
    When I load the stream page in a browser
    And I open the targets page in the browser
    And I follow Review of "m-82" in the browser
    And I press Delete on the review page in the browser, accepting its confirmation
    Then the browser is on "/targets"
    And the browser's targets page lists no "m-82"
    When I press the browser's Back
    Then the browser is on "/stream"

  @browser
  Scenario: In a real browser, a review page opened in a tab of its own goes up to the inbox in place of itself
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the targets page in a browser
    And I open the review page of "m-31" in a tab of its own in the browser
    And I follow Frame… in the browser
    And I press the browser's Back
    Then the browser is on "/targets/m-31"
    When I press Delete on the review page in the browser, accepting its confirmation
    Then the browser is on "/targets"
    And the browser's targets page lists no "m-31"

  @browser
  Scenario: In a real browser, the framing saved as a new target says so once, and Apply there goes back to its page saying nothing
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And the data directory holds 5 frames of "m-31--p2" in filter "L" binning "1x1" exposing "1m"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the targets page in a browser
    And I follow Review of "m-31" in the browser
    And I follow Frame… in the browser
    And I press Enter on the framing's "+" handle on the right in the browser
    Then the browser's bar shows the grid "2 × 1" beside Overlap
    When I press Apply in the browser
    And I press Save as a new target in the browser
    Then the browser is on "/targets/m-31-mosaic"
    And the browser's review page says "Framing saved as a new target."
    When I follow Frame… in the browser
    And I press Apply in the browser
    Then the browser is on "/targets/m-31-mosaic"
    And the browser's review page carries no banner

  @browser
  Scenario: In a real browser, Pause on the review page keeps what its form holds, and Back to the targets page shows the target paused
    Given a running rp orchestrator with an empty roster
    And I have added the active target "M 81"
    And a BFF pointed at rp
    When I open the targets page in a browser
    And I follow Review of "m-81" in the browser
    And I type "framed for the spring" into the review page's notes in the browser
    And I press Pause on the review page in the browser
    Then the browser's review page offers Activate
    And the browser's review page still holds the notes "framed for the spring"
    And the browser is on "/targets/m-81"
    When I press the browser's Back
    Then the browser is on "/targets"
    And the browser's targets page lists "m-81" as pending
