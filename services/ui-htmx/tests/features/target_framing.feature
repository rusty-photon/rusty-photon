Feature: Framing a target on the sky
  The review page loads the sky as a fragment once the page has rendered,
  its placeholder's loading animation turning meanwhile, since a target's
  first survey frame takes up to two minutes:
  an image of the sky around the target with the imaging train's frame
  drawn on it, a compass (north up, east left) and a 1° scale bar. The
  image is a frame of the sky-survey-camera instance the BFF's
  survey_camera block names, pointed at the target's centre at rotation 0
  and drawn with its row 0 at the top. The frame is the first imaging
  train's: its size is the train's field, from its focal length and its
  camera's geometry, which rp records in its configuration; its angle is
  the angle the train frames the target at, which on a train with no
  rotator is the angle its camera is mounted at, whatever the target's own
  angle says. Its corners are placed on the tangent plane at the target's
  centre, turned to the angle, and projected onto the image through the
  image's own gnomonic projection at the instance's plate scale. When the
  image cannot be had, the frame is drawn on a plain dark field, captioned
  with the reason, with Retry where asking again can help.

  Frame… under the sky opens the framing view, a page of its own, which
  answers without taking a survey frame: its bar names the target and the
  train, Apply cannot be pressed yet, and a placeholder with a loading
  animation loads the view once the page has rendered. The view is the
  same image, three frame diagonals wide round the target or the whole of
  it when narrower, with the saved frame dashed under the frame to move.
  A drag writes its offset in the image's pixels into the form's dx and
  dy; the readout folds them into east and north, the move from the saved
  centre in arcminutes on its tangent plane, through the image's
  projection, answers dx and dy at zero, and draws the frame the camera
  takes at the new centre, with the centre, the move, and how much of the
  saved field the new one keeps when the target has frames. Apply stores
  the centre the move reaches through update_target, a drag not yet read
  out included, which claims the target for the operator, and goes up to
  the review page, which draws the new framing; Cancel goes up to it and
  writes nothing (navigation.feature has what going up does to the
  browser's history).

  The frame, or a mosaic's grid, carries a plus just outside the middle of
  each side and a minus beside it where that side's column or row can go: a
  plus adds a column or row on its side, a minus takes it away, and the
  panels already placed keep their place and their numbers, a new one
  taking a number above every one the grid holds. They alone make and
  unmake a mosaic. A plus on a single frame makes it a 2 by 1 or 1 by 2
  mosaic round that frame, its anchor panel, which stays at the target's
  centre while the grid grows and shrinks round it: panel 1, or the anchor
  panel of the stored mosaic the frame was shrunk out of, whose frames lie
  under that panel's number until Apply. A minus that leaves one panel
  makes the mosaic a single frame where that panel was. In a mosaic stored
  without an anchor panel a press moves the centre half a step toward a
  plus and away from a minus. No minus is drawn that rp would refuse: on a
  side that holds a panel with Light frames or the anchor panel, or where
  it would leave one panel with frames that is not the anchor panel.

  While the framing is a mosaic the bar names its grid as text (columns by
  rows along the frame's width and height) and offers Overlap 10 to 30
  percent, which opens on a stored mosaic's own overlap and on 15 for a
  single frame, is what a plus grows a single frame at, and stays as chosen
  through the presses; a single frame's bar shows neither. The drawing
  shows the whole image with the mosaic's panels where rp-targets'
  Mosaic::panels places them, the geometry rp images them by, numbered as
  rp numbers them, and a caption naming the mosaic's extent, its planned
  integration and the smallest overlap between neighbouring frames. A press
  is written into the form's handles and read out; the readout answers the
  bar's grid, blank for a single frame, its panels' numbers and its anchor
  panel with it, out of band, and the part of the image shown when the
  press makes a mosaic of a single frame or a single frame of a mosaic.

  Apply sends the mosaic block with the centre: the grid with every cell's
  number, whatever changed, and its anchor panel when it has one. Growing
  a target that has frames round its frame, Apply moves them into the
  anchor panel's slug, and shrinking a mosaic to its anchor panel, back;
  the readout says so before Apply does. While Apply's request waits, as
  it does for a frame in progress, the bar says so and Apply cannot be
  pressed again. rp refuses a mosaic whose new panel's slug holds frames
  that are not its own; the view then offers Save as a new target, which
  adds the framing as a new target named after the original,
  " mosaic" and a number until its slug is free, with the original's goals,
  angle, notes, scheduling, grading and active state, and pauses an active
  original. The review page's sky draws a mosaic's panels the same way,
  numbered.

  The drawing zooms: two fingers pinch it round their midpoint, the bar's
  minus and plus zoom it out and in twice round its centre, and Fit returns
  to the framing's own view. A zoom is a view of the same drawing, within
  the widest view, four times the image's width and height round its
  centre, and no narrower than an eighth of the framing's own part of the
  image, which the drawing carries as data-widest and data-min-width beside
  the framing's own view as data-fit. That view is the framing's own part,
  three frame diagonals for a single frame and the whole image for a
  mosaic, widened past it at the image's proportions where the frame or the
  grid with its handles reaches past that part. The script writes the zoom
  into the bar's zoom field, outside the drawing the readout answers, and
  the readout draws the drawing through it, the compass and the scale bar
  in its corners, a press that makes or unmakes a mosaic keeping it. One
  finger drags the frame; a second finger puts the frame back where the
  drag found it, so two fingers never move it.

  Under everything the drawing draws the plain dark field over the widest
  view, then the wider survey image and the survey image by reference. The
  view, or the first readout after it, that finds the drawing, or the frame
  or grid with its handles, reaching past the survey image asks for the
  wider survey image, once per page, through the slot framing-wider: a
  frame of the same sky-survey-camera at the saved centre at four times the
  survey image's field, which the slot defines as framing-wider-image four
  times the image's size round its centre, asking for the readout again
  once it is swapped in. It is asked for only from an instance on
  hips2fits, which these scenarios' colour survey is; over the plain field,
  or from SkyView, the slot starts at none.

  The sky-survey-camera these scenarios run renders its frames from a stub
  of NASA SkyView and CDS hips2fits, so no scenario reaches either. It starts pointed at RA
  83.8221 degrees Dec -5.3911 degrees, until a frame points it at a
  target. The rig's imaging train
  "main" is rig2's: 530 mm with a camera of 9576 by 6384 pixels of 3.76 µm,
  a field of 3.89° by 2.59°, its camera mounted at 351.5° and no rotator.
  A sky-survey-camera of 10 µm pixels at 43 mm takes 47.97″ a pixel.

  Scenario: The frame is drawn at the train's angle on a survey image taken at the target's centre
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 400 by 300 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the review page for "m-31"
    Then the review page loads its sky from "/targets/m-31/sky" when it loads
    And the sky's placeholder says "Drawing the sky… A target's first survey frame takes up to two minutes." beside its loading animation
    When the review page loads its sky
    Then the sky-survey-camera is pointed at RA 10.5 degrees Dec 41.25 degrees at rotation 0
    And the sky shows the survey image of 400 by 300 pixels
    And the frame of "main" is drawn at 351.5 degrees with its corners at these pixels:
      | x      | y      |
      | 69.94  | 32.11  |
      | 358.85 | 75.28  |
      | 330.06 | 267.89 |
      | 41.15  | 224.72 |
    And the sky carries a compass and a scale bar of 75.05 pixels labelled "1°"
    And the sky's caption reads "Survey image, DSS2 Red from NASA SkyView, 5.33° × 4.00° · main 3.89° × 2.59° at 351.5°, no rotator"
    And the sky offers no Retry

  Scenario: A colour survey's image is drawn in colour, and its caption credits hips2fits
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 400 by 300 pixels of 10 µm at 43 mm showing the colour survey "CDS/P/DSS2/color"
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the review page for "m-31"
    And the review page loads its sky
    Then the sky shows the survey image of 400 by 300 pixels
    And the survey image is the colour of the stub's cutout
    And the sky's caption reads "Survey image, CDS/P/DSS2/color from CDS hips2fits, 5.33° × 4.00° · main 3.89° × 2.59° at 351.5°, no rotator"

  Scenario: The review page folds the name, angle and notes under the angle the frame is at
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a BFF pointed at rp
    When I open the review page for "m-31"
    Then the name, angle and notes are folded under the summary "Name, angle and notes · the frame is at 351.5°"
    And the position angle hint says "main has no rotator: its frames are at 351.5°"

  Scenario: A train whose camera's geometry rp has not recorded draws the image with no frame
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera whose geometry is not recorded
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 400 by 300 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the review page for "m-31"
    And the review page loads its sky
    Then the sky shows the survey image of 400 by 300 pixels
    And the sky draws no frame
    And the sky says "the field of main is not known until its camera connects"

  Scenario: With no survey camera configured the frame is drawn on a plain field
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a BFF pointed at rp
    When I open the review page for "m-31"
    And the review page loads its sky
    Then the sky shows a plain field of 1200 by 800 pixels
    And the frame of "main" is drawn at 351.5 degrees
    And the sky says "No survey camera is configured"
    And the sky offers no Retry

  Scenario: With the survey camera unreachable the frame is drawn on a plain field with the reason and Retry
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a BFF pointed at rp and at a survey camera nothing answers at
    When I open the review page for "m-31"
    And the review page loads its sky
    Then the sky shows a plain field of 1200 by 800 pixels
    And the frame of "main" is drawn at 351.5 degrees
    And the sky says "the survey camera is unreachable"
    And the sky offers Retry from "/targets/m-31/sky"
    When I press Retry on the sky
    Then the sky shows a plain field of 1200 by 800 pixels
    And the sky says "the survey camera is unreachable"

  Scenario: The framing view's page answers before its survey frame, and then loads the view
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view's page for "m-31"
    Then the framing view is a page of its own that loads "/assets/framing.js"
    And the page loads the script "/assets/nav.js"
    And the framing bar reads "M 31" and "main · 3.89° × 2.59° · 351.5° · no rotator"
    And the framing view's page loads its view from "/targets/m-31/frame/view" when it loads, saying "Taking the survey image… A target's first survey frame takes up to two minutes." beside its loading animation
    And the framing view's Apply cannot be pressed until its view loads
    And the sky-survey-camera is still pointed where it starts, at RA 83.8221 degrees Dec -5.3911 degrees
    When the framing view loads its view
    Then the sky-survey-camera is pointed at RA 10.5 degrees Dec 41.25 degrees at rotation 0
    And the framing view shows the survey image of 1200 by 800 pixels through the view "73.37 48.91 1053.26 702.17"
    And the frame to move is drawn at 351.5 degrees over the saved frame
    And the framing view offers Cancel up to "/targets/m-31"

  Scenario: The framing view shows the survey image with the saved frame under the frame to move
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with a goal of 100 frames in filter "L" exposing "1m"
    And the data directory holds 62 frames of "m-31" in filter "L" binning "1x1" exposing "1m"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the review page for "m-31"
    And I follow Frame… on the review page
    Then the framing view is a page of its own that loads "/assets/framing.js"
    And the framing bar reads "M 31" and "main · 3.89° × 2.59° · 351.5° · no rotator"
    And the framing view shows the survey image of 1200 by 800 pixels through the view "73.37 48.91 1053.26 702.17"
    And the frame to move is drawn at 351.5 degrees over the saved frame
    And the framing form holds a move of 0.0 arcminutes east and 0.0 north with no drag
    And the readout reads "RA 0.7000 h · Dec +41.250° · the saved centre"
    And the readout says "62 frames taken · the new field keeps 100 % of the saved one"
    And the framing view offers Cancel up to "/targets/m-31"

  Scenario: The readout of a drag names the centre the image's projection takes it to
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with a goal of 100 frames in filter "L" exposing "1m"
    And the data directory holds 62 frames of "m-31" in filter "L" binning "1x1" exposing "1m"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    And I drag the frame by -75 by 0 image pixels
    And the readout answers
    Then the framing form holds a move of 59.961 arcminutes east and 0.0 north with no drag
    And the readout reads "RA 0.7886 h · Dec +41.242° · moved 60.0′ east"
    And the readout says "62 frames taken · the new field keeps 70 % of the saved one"
    And the frame to move is drawn at 351.5 degrees with its corners at these pixels:
      | x      | y      |
      | 396.65 | 280.05 |
      | 684.92 | 327.76 |
      | 653.22 | 519.82 |
      | 364.87 | 472.34 |

  Scenario: Apply stores the centre the framing reached and claims the target
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And a planetarium import is pending at RA 0.712319 hours Dec 41.269056 degrees as "m-31"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    And I drag the frame by -75 by 40 image pixels
    And the readout answers
    Then the readout reads "RA 0.8002 h · Dec +40.729° · moved 60.0′ east and 32.0′ south"
    When I press Apply
    Then Apply goes up to "/targets/m-31"
    And the stored target "m-31" is at RA 0.8002250 hours Dec 40.7285838 degrees
    And the stored target "m-31" was last touched by "operator"
    When I follow Apply up to the review page
    Then the review page of "M 31" is shown
    And the review page carries no banner

  Scenario: Apply folds in a drag the readout has not answered yet
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And a planetarium import is pending at RA 0.712319 hours Dec 41.269056 degrees as "m-31"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    And I drag the frame by -75 by 40 image pixels
    And I press Apply
    Then Apply goes up to "/targets/m-31"
    And the stored target "m-31" is at RA 0.8002250 hours Dec 40.7285838 degrees

  Scenario: Cancel returns to the review page and writes nothing
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And a planetarium import is pending at RA 0.712319 hours Dec 41.269056 degrees as "m-31"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    And I drag the frame by -75 by 40 image pixels
    And the readout answers
    And I press Cancel
    Then the review page of "M 31" is shown
    And the stored target "m-31" is at RA 0.712319 hours Dec 41.269056 degrees
    And the stored target "m-31" was last touched by "planetarium-bridge"

  Scenario: With no survey camera configured the framing view frames on the plain field
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    Then the framing view shows a plain field of 1200 by 800 pixels through the view "0.00 0.00 1200.00 800.00"
    And the framing view says "No survey camera is configured"
    And the frame to move is drawn at 351.5 degrees over the saved frame

  Scenario: With the survey camera unreachable the framing view frames on the plain field, and Retry asks for the view again
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a BFF pointed at rp and at a survey camera nothing answers at
    When I open the framing view for "m-31"
    Then the framing view shows a plain field of 1200 by 800 pixels through the view "0.00 0.00 1200.00 800.00"
    And the framing view says "the survey camera is unreachable"
    And the framing view offers Retry from "/targets/m-31/frame/view"
    When I press Retry on the framing view
    Then the framing view shows a plain field of 1200 by 800 pixels through the view "0.00 0.00 1200.00 800.00"
    And the framing view says "the survey camera is unreachable"
    And the frame to move is drawn at 351.5 degrees over the saved frame

  Scenario: The framing view of a target rp does not hold says so, with Retry and no Apply
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And a BFF pointed at rp
    When I open the framing view's page for "m-99"
    Then the framing view cannot be drawn, saying "no target with slug"
    And the framing view offers Retry from "/targets/m-99/frame/view"

  Scenario: A mosaic stored without an anchor panel is drawn as the panels rp places, and Apply stores it grown, still without one
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added this target through rp's add_target:
      """
      {"display_name": "M 31", "ra_hours": 0.7, "dec_degrees": 41.25, "active": false,
       "goals": [{"filter": "L", "binning": "1x1", "exposure_duration": "1m", "desired_count": 100}],
       "mosaic": {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15}}
      """
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    Then the framing bar names the grid "2 × 1" beside Overlap offering "10, 15, 20, 25, 30" with "15" chosen, and offers no menu of grids
    When I choose the overlap "20"
    Then the framing view shows the survey image of 1200 by 800 pixels through the view "0.00 0.00 1200.00 800.00"
    And the 2 by 1 panels to move are numbered from the top left along each row and down the rows
    When I press the framing's "+" handle on the bottom
    And the readout answers
    Then the framing bar names the grid "2 × 2"
    And the 2 by 2 panels to move are numbered from the top left along each row and down the rows
    And the mosaic caption reads "2 × 2 mosaic · 7.01° × 4.67° · 6h 40m planned · overlap at least 18.4 %"
    When I press Apply
    Then Apply goes up to "/targets/m-31"
    And the stored target "m-31" is the mosaic {"train_id": "main", "columns": 2, "rows": 2, "overlap_percent": 20, "numbers": [1, 2, 3, 4]}
    When I open the framing view for "m-31"
    Then the framing bar names the grid "2 × 2" with Overlap at "20"
    And the panels to move lie at the centres rp reports for the panels of "m-31"
    When I open the review page for "m-31"
    And the review page loads its sky
    Then the sky draws the panels at the centres rp reports for the panels of "m-31"

  Scenario: A mosaic rp refuses for the frames under a new panel's slug is saved as a new target beside the original, which pauses when it is active
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added this target through rp's add_target:
      """
      {"display_name": "M 31", "ra_hours": 0.7, "dec_degrees": 41.25, "active": true,
       "position_angle_degrees": 30, "notes": "Andromeda, framed wide",
       "goals": [{"filter": "L", "binning": "1x1", "exposure_duration": "1m", "desired_count": 100}],
       "scheduling": {"min_altitude_degrees": 35}, "grading": {"max_hfr_pixels": 3.5, "min_transparency": 0.8}}
      """
    And the data directory holds 62 frames of "m-31" in filter "L" binning "1x1" exposing "1m"
    And the data directory holds 5 frames of "m-31--p2" in filter "L" binning "1x1" exposing "1m"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    And I press the framing's "+" handle on the right
    And the readout answers
    And I press Apply
    Then the framing banner says "rp refused the framing: mosaic: the slugs of `m-31`'s panels already hold Light frames (m-31--p2: 5), taken where another grid put its panels, which these panels would count; make the mosaic a new target beside it"
    And the framing banner offers Save as a new target from "/targets/m-31/frame/new"
    When I press Save as a new target
    Then Save as a new target opens "/targets/m-31-mosaic?framing=new&paused=m-31" in place of the view
    And the stored target "m-31-mosaic" is the mosaic {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    And the stored target "m-31-mosaic" carries the goals, position angle, notes, scheduling and grading of "m-31"
    And the stored target "m-31-mosaic" is active
    And the stored target "m-31" is paused
    And the stored target "m-31" is at RA 0.7 hours Dec 41.25 degrees
    When I follow Save as a new target to the new target's page
    Then the review page says "Framing saved as a new target. m-31 is paused."

  Scenario: A second new target of the same original is a target of its own, not an edit of the first
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with a goal of 100 frames in filter "L" exposing "1m"
    And the data directory holds 5 frames of "m-31--p2" in filter "L" binning "1x1" exposing "1m"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    And I press the framing's "+" handle on the right
    And the readout answers
    And I press Apply
    And I press Save as a new target
    Then Save as a new target opens "/targets/m-31-mosaic?framing=new" in place of the view
    When I open the framing view for "m-31"
    And I press the framing's "+" handle on the right
    And I press the framing's "+" handle on the right
    And I press the framing's "+" handle on the bottom
    And the readout answers
    And I choose the overlap "20"
    Then the framing bar names the grid "3 × 2"
    When I press Apply
    And I press Save as a new target
    Then Save as a new target opens "/targets/m-31-mosaic-2?framing=new" in place of the view
    And the stored target "m-31-mosaic" is the mosaic {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    And the stored target "m-31-mosaic-2" is the mosaic {"train_id": "main", "columns": 3, "rows": 2, "overlap_percent": 20, "numbers": [1, 2, 3, 4, 5, 6], "anchor": 1}
    And the stored target "m-31-mosaic-2" is pending
    And the stored target "m-31" is pending

  Scenario: The zoom the bar carries is the view each readout draws, through a drag and a plus that makes the frame a mosaic
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    Then the framing bar offers zoom out, zoom in and Fit beside an empty zoom
    And the drawing fits the view "73.37 48.91 1053.26 702.17" and zooms to no narrower than 131.66 pixels
    When I zoom the framing view to "500 300 200 133.33"
    And I drag the frame by -75 by 0 image pixels
    And the readout answers
    Then the framing view shows the survey image of 1200 by 800 pixels through the view "500.00 300.00 200.00 133.33"
    And the drawing fits the view "73.37 48.91 1053.26 702.17" and zooms to no narrower than 131.66 pixels
    And the compass and a scale bar of 75.05 pixels labelled "1°" are drawn in the corner of the view "500.00 300.00 200.00 133.33"
    And the readout reads "RA 0.7886 h · Dec +41.242° · moved 60.0′ east"
    When I press the framing's "+" handle on the right
    And the readout answers
    Then the bar's zoom holds "500.00 300.00 200.00 133.33"
    And the framing view shows the survey image of 1200 by 800 pixels through the view "500.00 300.00 200.00 133.33"
    And the drawing fits the view "0.00 0.00 1200.00 800.00" and zooms to no narrower than 150.00 pixels

  Scenario: Zoomed out past a survey image from hips2fits, the readout asks for the wider survey image, which lies four times the image round its centre
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm showing the colour survey "CDS/P/DSS2/color"
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    Then the drawing fits the view "73.37 48.91 1053.26 702.17" and zooms to no narrower than 131.66 pixels
    And the drawing zooms within the widest view "-1800.00 -1200.00 4800.00 3200.00"
    And the framing view's wider survey image is not asked for yet
    When I zoom the framing view to "-600 -400 2400 1600"
    And the readout answers
    Then the framing view shows the survey image of 1200 by 800 pixels through the view "-600.00 -400.00 2400.00 1600.00"
    And the drawing draws the plain field over "-1800.00 -1200.00 4800.00 3200.00" under the wider survey image and the survey image
    And the readout asks for the wider survey image from "/targets/m-31/frame/wider", saying "Taking a wider survey image…"
    When the wider survey image loads
    Then the framing view holds the wider survey image of 1200 by 800 pixels over "-1800.00 -1200.00 4800.00 3200.00"
    And the wider survey image's answer asks for the readout once it is swapped in
    And the sky-survey-camera reports a field of 63.96 by 42.64 degrees
    When the readout answers
    Then the readout asks for no wider survey image
    And the framing view holds the wider survey image of 1200 by 800 pixels over "-1800.00 -1200.00 4800.00 3200.00"

  Scenario: A single frame grown past a hips2fits survey image widens the view Fit returns to for its handles, and the wider image ends the line that the mosaic reaches beyond the survey image
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm showing the colour survey "CDS/P/DSS2/color"
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    And I press the framing's "+" handle on the right
    And I press the framing's "+" handle on the right
    And I press the framing's "+" handle on the right
    And I press the framing's "+" handle on the right
    And the readout answers
    Then the framing bar names the grid "5 × 1"
    And the drawing fits a view wider than the survey image that holds every handle
    And the readout's mosaic line reads "The mosaic reaches beyond the survey image, which shows it as far as it reaches."
    And the readout asks for the wider survey image from "/targets/m-31/frame/wider", saying "Taking a wider survey image…"
    When the wider survey image loads
    And the readout answers
    Then the readout says nothing of the mosaic reaching beyond an image
    And the readout asks for no wider survey image

  Scenario: Over a survey image from SkyView the view asks for no wider survey image
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    Then the framing view's wider survey image is "none"
    When I zoom the framing view to "-600 -400 2400 1600"
    And the readout answers
    Then the framing view shows the survey image of 1200 by 800 pixels through the view "-600.00 -400.00 2400.00 1600.00"
    And the readout asks for no wider survey image
    And the framing view's wider survey image is "none"

  Scenario: Over the plain field the view asks for no wider survey image
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a BFF pointed at rp
    When I open the framing view for "m-31"
    Then the framing view's wider survey image is "none"
    When I zoom the framing view to "-600 -400 2400 1600"
    And the readout answers
    Then the framing view shows a plain field of 1200 by 800 pixels through the view "-600.00 -400.00 2400.00 1600.00"
    And the readout asks for no wider survey image

  Scenario: A wider survey image the survey refuses says why with Retry, and the readout's line names the survey image
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm showing the colour survey "CDS/P/DSS2/color" from a survey that refuses cutouts wider than 20 degrees
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    And I press the framing's "+" handle on the right
    And I press the framing's "+" handle on the right
    And I press the framing's "+" handle on the right
    And I press the framing's "+" handle on the right
    And the readout answers
    And the wider survey image loads
    Then the framing view's wider survey image failed, saying "The wider survey image could not be had: the survey camera's exposure failed", with Retry from "/targets/m-31/frame/wider"
    And the readout's mosaic line reads "The mosaic reaches beyond the survey image, which shows it as far as it reaches."
    When I press Retry on the wider survey image
    Then the framing view's wider survey image failed, saying "a cutout 64.0° wide is wider than 20°", with Retry from "/targets/m-31/frame/wider"

  Scenario: A plus on a single frame makes it the anchor panel of a 2 by 1 mosaic, and Apply stores it at the saved centre
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    Then the framing bar names no grid, and holds Overlap offering "10, 15, 20, 25, 30" with "15" chosen
    And the framing drawing offers the handles "add-left, add-right, add-top, add-bottom"
    When I press the framing's "+" handle on the right
    And the readout answers
    Then the framing bar names the grid "2 × 1"
    And the framing form holds no press
    And the bar's zoom holds "73.37 48.91 1053.26 702.17"
    And the framing view shows the survey image of 1200 by 800 pixels through the view "73.37 48.91 1053.26 702.17"
    And panel 1 to move lies where the saved frame lies
    And the readout reads "RA 0.7000 h · Dec +41.250° · the saved centre"
    And the framing drawing offers the handles "add-left, add-right, remove-right, add-top, add-bottom"
    When I press Apply
    Then Apply goes up to "/targets/m-31"
    And the stored target "m-31" is the mosaic {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    And the stored target "m-31" is at RA 0.7 hours Dec 41.25 degrees
    And the stored target "m-31" places its panel 1 at RA 0.7 hours Dec 41.25 degrees

  Scenario: A target with frames grown round its frame has them moved into its anchor panel, and shrunk back to it, back
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with a goal of 100 frames in filter "L" exposing "1m"
    And the data directory holds 62 frames of "m-31" in filter "L" binning "1x1" exposing "1m"
    And each frame of "m-31" has its ".json" and its ".wcs" beside it
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    And I press the framing's "+" handle on the right
    And the readout answers
    Then the readout says "62 frames taken · Apply moves them to panel 1 (m-31--p1)"
    When I press Apply
    Then Apply goes up to "/targets/m-31"
    And the stored target "m-31" is the mosaic {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [1, 2], "anchor": 1}
    And the data directory holds 186 files, each under "m-31--p1" and named for it
    And rp counts 62 Light frames of panel 1 of "m-31"
    And rp counts 0 Light frames of panel 2 of "m-31"
    When I open the framing view for "m-31"
    Then the readout says "62 frames taken · each panel keeps at least 100 % of its saved field"
    And the framing drawing offers the handles "add-left, add-right, remove-right, add-top, add-bottom"
    When I press the framing's "−" handle on the right
    And the readout answers
    Then the framing bar names no grid
    And the readout says "62 frames taken · Apply moves them back to m-31"
    When I press Apply
    Then Apply goes up to "/targets/m-31"
    And the stored target "m-31" is a single frame at RA 0.7 hours Dec 41.25 degrees
    And the data directory holds 186 files, each under "m-31" and named for it
    And rp counts 62 Light frames of the single frame "m-31"

  Scenario: A frame shrunk out of a mosaic is grown again round its own panel's number, at the overlap chosen
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added this target through rp's add_target:
      """
      {"display_name": "M 31", "ra_hours": 0.7, "dec_degrees": 41.25, "active": false,
       "mosaic": {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15,
                  "numbers": [3, 5], "anchor": 3}}
      """
    And the data directory holds 5 frames of "m-31--p3" in filter "L" binning "1x1" exposing "1m"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    And I choose the overlap "25"
    And I press the framing's "−" handle on the right
    And the readout answers
    Then the framing bar names no grid
    And the readout says "5 frames taken · Apply moves them back to m-31"
    When I press the framing's "+" handle on the left
    And the readout answers
    Then the framing bar names the grid "2 × 1"
    And the 2 by 1 panels to move are numbered "4, 3" along each row and down the rows
    When I press Apply
    Then Apply goes up to "/targets/m-31"
    And the stored target "m-31" is the mosaic {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 25, "numbers": [4, 3], "anchor": 3}
    And rp counts 5 Light frames of panel 3 of "m-31"

  Scenario: A grid grown on two sides keeps each panel's number and place, through a drag and a change of overlap
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    And I press the framing's "+" handle on the right
    And I press the framing's "+" handle on the left
    And the readout answers
    Then the 3 by 1 panels to move are numbered "3, 1, 2" along each row and down the rows
    And panel 1 to move lies where the saved frame lies
    When I press the framing's "+" handle on the bottom
    And the readout answers
    Then the 3 by 2 panels to move are numbered "3, 1, 2, 4, 5, 6" along each row and down the rows
    And panel 1 to move lies where the saved frame lies
    When I drag the frame by -75 by 0 image pixels
    And the readout answers
    And I choose the overlap "20"
    Then the 3 by 2 panels to move are numbered "3, 1, 2, 4, 5, 6" along each row and down the rows
    When I press the framing's "−" handle on the left
    And I press Apply
    Then Apply goes up to "/targets/m-31"
    And the stored target "m-31" is the mosaic {"train_id": "main", "columns": 2, "rows": 2, "overlap_percent": 20, "numbers": [1, 2, 5, 6], "anchor": 1}
    When I open the framing view for "m-31"
    Then the 2 by 2 panels to move are numbered "1, 2, 5, 6" along each row and down the rows
    And the panels to move lie at the centres rp reports for the panels of "m-31"

  # A block written without its numbers counts its cells afresh, and rp,
  # which sees one panel with frames keep its place from no other, takes it.
  Scenario: Apply of a drag sends a stored mosaic's panel numbers back, so a panel's frames keep their place
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added this target through rp's add_target:
      """
      {"display_name": "M 31", "ra_hours": 0.7, "dec_degrees": 41.25, "active": false,
       "mosaic": {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [2, 1]}}
      """
    And the data directory holds 5 frames of "m-31--p2" in filter "L" binning "1x1" exposing "1m"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    Then the 2 by 1 panels to move are numbered "2, 1" along each row and down the rows
    When I drag the frame by -75 by 0 image pixels
    And I press Apply
    Then Apply goes up to "/targets/m-31"
    And the stored target "m-31" is the mosaic {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [2, 1]}

  Scenario: No minus is drawn that would leave a panel's frames to no panel
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added this target through rp's add_target:
      """
      {"display_name": "M 31", "ra_hours": 0.7, "dec_degrees": 41.25, "active": false,
       "mosaic": {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15}}
      """
    And I have added this target through rp's add_target:
      """
      {"display_name": "M 33", "ra_hours": 1.564, "dec_degrees": 30.66, "active": false,
       "mosaic": {"train_id": "main", "columns": 3, "rows": 2, "overlap_percent": 15,
                  "numbers": [3, 1, 2, 4, 5, 6], "anchor": 1}}
      """
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    Then the framing drawing offers the handles "add-left, remove-left, add-right, remove-right, add-top, add-bottom"
    When I open the framing view for "m-33"
    Then the framing drawing offers the handles "add-left, remove-left, add-right, remove-right, add-top, add-bottom, remove-bottom"
    Given the data directory holds 1 frame of "m-31--p1" in filter "L" binning "1x1" exposing "1m"
    And the data directory holds 1 frame of "m-33--p6" in filter "L" binning "1x1" exposing "1m"
    When I open the framing view for "m-31"
    Then the framing drawing offers the handles "add-left, add-right, add-top, add-bottom"
    When I open the framing view for "m-33"
    Then the framing drawing offers the handles "add-left, remove-left, add-right, add-top, add-bottom"

  Scenario: A framing round its anchor panel saved as a new target has its panels where the drawing showed them
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And the data directory holds 5 frames of "m-31--p2" in filter "L" binning "1x1" exposing "1m"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31"
    And I press the framing's "+" handle on the left
    And the readout answers
    And I press Apply
    Then the framing banner offers Save as a new target from "/targets/m-31/frame/new"
    When I press Save as a new target
    Then Save as a new target opens "/targets/m-31-mosaic?framing=new" in place of the view
    And the stored target "m-31-mosaic" is the mosaic {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15, "numbers": [2, 1], "anchor": 1}
    And the panels to move lie at the centres rp reports for the panels of "m-31-mosaic"

  Scenario: A minus that leaves one panel makes the mosaic a single frame where that panel was, and Apply stores no mosaic
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added this target through rp's add_target:
      """
      {"display_name": "M 31", "ra_hours": 0.7, "dec_degrees": 41.25, "active": false,
       "mosaic": {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 15}}
      """
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I note where rp places panel 1 of "m-31"
    And I open the framing view for "m-31"
    Then the framing bar names the grid "2 × 1" with Overlap at "15"
    When I press the framing's "−" handle on the right
    And the readout answers
    Then the framing bar names no grid
    And the framing form holds no press
    And the frame to move lies where panel 1 of the saved mosaic lies
    When I press Apply
    Then Apply goes up to "/targets/m-31"
    And the stored target "m-31" is a single frame where rp placed its panel 1

  @browser
  Scenario: A drag in a real browser moves the frame, the readout follows, and Apply saves where it reached
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And a planetarium import is pending at RA 0.712319 hours Dec 41.269056 degrees as "m-31"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    And I drag the frame 150 screen pixels left and 60 down in the browser
    Then the browser's readout names a move east and south
    And the browser draws the frame to move away from the saved frame
    When I press Apply in the browser
    Then the browser is on "/targets/m-31"
    And the stored target "m-31" is at the centre the browser's readout named
    And the stored target "m-31" was last touched by "operator"

  @browser
  Scenario: Arrow keys nudge the frame by 1′, and by 5′ with Shift, in a real browser
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    And I press the left arrow key in the browser
    Then the browser's readout reads "RA 0.7015 h · Dec +41.250° · moved 1.0′ east"
    When I press the down arrow key with Shift in the browser
    Then the browser's readout reads "RA 0.7015 h · Dec +41.167° · moved 1.0′ east and 5.0′ south"

  @browser
  Scenario: Retry in a real browser loads the view again, whose frame the arrow keys nudge once a press
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a BFF pointed at rp and at a survey camera nothing answers at
    When I open the framing view for "m-31" in a browser
    And I press Retry on the framing view in the browser
    And I press the left arrow key in the browser
    Then the browser's readout reads "RA 0.7015 h · Dec +41.250° · moved 1.0′ east"

  @browser
  Scenario: Plus zooms the drawing in a real browser, a readout keeps the zoom, and Fit returns to the frame's own view
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    And I press the zoom's "+" in the browser
    Then the browser's drawing shows half the view Fit returns to round the same centre, and the zoom holds it
    And the browser draws the compass in the corner of the zoom
    When I press the left arrow key where the focus is in the browser
    Then the browser's readout reads "RA 0.7015 h · Dec +41.250° · moved 1.0′ east"
    And the browser's drawing still shows the zoom
    When I press the zoom's "Fit" in the browser
    Then the browser's drawing shows the view Fit returns to with an empty zoom

  @browser
  Scenario: Zoomed in, a drag in a real browser moves the frame by the drag in the image's pixels
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    And I press the zoom's "+" in the browser
    Then the browser's drawing shows half the view Fit returns to round the same centre, and the zoom holds it
    When I press the zoom's "+" in the browser
    And I drag the frame 120 screen pixels left and 0 down in the browser
    Then the browser's readout names the move of 120 screen pixels left over the drawing's scale

  @browser
  Scenario: Zoomed out in a real browser the drawing stops at its widest view, and the wider survey image comes under the survey image
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm showing the colour survey "CDS/P/DSS2/color"
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    And I press the zoom's "−" in the browser
    And I press the zoom's "−" in the browser
    And I press the zoom's "−" in the browser
    Then the browser's drawing shows its widest view, and the zoom holds it
    When I press the zoom's "−" in the browser
    Then the browser's drawing shows its widest view, and the zoom holds it
    And the browser draws the wider survey image under the survey image, four times its size round its centre

  # @touch: the scenario drives touch pointers, which only Firefox's WebDriver
  # simulates of the engines the suite drives (tests/bdd.rs).
  @browser @touch
  Scenario: Two fingers in a real browser never move the frame, and spreading they zoom the drawing round their midpoint
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    And one finger drags the frame 80 screen pixels left and a second touches 100 pixels right of it, the two spreading 100 pixels further apart, in the browser
    Then the browser's drawing is zoomed in 2 times round the fingers' midpoint
    And the browser's readout reads "RA 0.7000 h · Dec +41.250° · the saved centre"
    And the browser's frame to move lies over the saved frame with nothing dragged

  # A target with frames, so that rp's taking of a mosaic a plus made of it
  # is seen from the browser too.
  @browser
  Scenario: The bar in a real browser shows a grid and Overlap only while the framing is a mosaic, and keeps the overlap chosen through a minus and a plus
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And the data directory holds 62 frames of "m-31" in filter "L" binning "1x1" exposing "1m"
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    Then the browser's bar shows no grid and no Overlap, and offers "−, +, Fit, Cancel, Apply" and nothing else
    When I press Enter on the framing's "+" handle on the right in the browser
    Then the browser's bar shows the grid "2 × 1" beside Overlap
    And the browser's mosaic line says "2 × 1 mosaic · 7.20° × 2.59°"
    When I choose the overlap "30 %" in the browser
    Then the browser's mosaic line says "2 × 1 mosaic · 6.62° × 2.59°"
    When I press Enter on the framing's "−" handle on the right in the browser
    Then the browser's bar shows no grid and no Overlap, and offers "−, +, Fit, Cancel, Apply" and nothing else
    When I press Enter on the framing's "+" handle on the left in the browser
    Then the browser's bar shows the grid "2 × 1" beside Overlap
    And the browser's mosaic line says "2 × 1 mosaic · 6.62° × 2.59°"
    When I press Apply in the browser
    Then the browser is on "/targets/m-31"
    And the stored target "m-31" is the mosaic {"train_id": "main", "columns": 2, "rows": 1, "overlap_percent": 30, "numbers": [2, 1], "anchor": 1}
    And rp counts 62 Light frames of panel 1 of "m-31"

  @browser
  Scenario: A plus pressed in a real browser grows the grid with the frame where it was on the screen, a minus takes it away, and zoomed the handles keep their size
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    And I note where the browser draws the frame to move
    And I click the framing's "+" handle on the right in the browser, the mouse moving 3 pixels while its button is down
    Then the browser's bar shows the grid "2 × 1" beside Overlap
    And the browser draws panel 1 where the frame was
    When I click the framing's "−" handle on the right in the browser, the mouse moving 3 pixels while its button is down
    Then the browser's bar shows no grid and no Overlap, and offers "−, +, Fit, Cancel, Apply" and nothing else
    And the browser draws the frame to move where it was
    When I press the zoom's "+" in the browser
    Then the browser's drawing shows half the view Fit returns to round the same centre, and the zoom holds it
    And the browser draws the compass in the corner of the zoom
    And the browser draws each handle a twelfth of the drawing's height across
    When I press Enter on the framing's "+" handle on the top in the browser
    Then the browser's bar shows the grid "1 × 2" beside Overlap
    When I press Enter on the framing's "+" handle on the bottom in the browser
    Then the browser's bar shows the grid "1 × 3" beside Overlap
    And the browser's focus is on the framing's "+" handle on the bottom
    And the browser's drawing numbers the panels "2, 1, 3"
    When I press Apply in the browser
    Then the browser is on "/targets/m-31"
    And the stored target "m-31" is the mosaic {"train_id": "main", "columns": 1, "rows": 3, "overlap_percent": 15, "numbers": [2, 1, 3], "anchor": 1}

  @browser
  Scenario: While Apply's request waits, the bar in a real browser says what for, and Apply cannot be pressed again
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    Then the browser's bar says nothing of a frame in progress, and Apply can be pressed
    When Apply's request is held in the browser
    And I press Apply in the browser
    Then the browser's bar says "Waiting for the frame in progress…", and Apply cannot be pressed
    When I press the left arrow key in the browser
    Then the browser's readout reads "RA 0.7015 h · Dec +41.250° · moved 1.0′ east"
    And the browser's bar says "Waiting for the frame in progress…", and Apply cannot be pressed
    When the browser lets Apply's request go
    Then the browser is on "/targets/m-31"
    And the stored target "m-31" is at RA 0.7 hours Dec 41.25 degrees

  # @touch: the scenario taps the handles with a touch pointer, which only
  # Firefox's WebDriver simulates of the engines the suite drives
  # (tests/bdd.rs); the scenario before it presses them with the mouse and
  # the keyboard in every engine.
  @browser @touch
  Scenario: A handle tapped in a real browser presses it, as a click does
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 1200 by 800 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the framing view for "m-31" in a browser
    And I note where the browser draws the frame to move
    And I click the framing's "+" handle on the right in the browser, the mouse moving 3 pixels while its button is down
    Then the browser's bar shows the grid "2 × 1" beside Overlap
    When I tap the framing's "−" handle on the right in the browser
    Then the browser's bar shows no grid and no Overlap, and offers "−, +, Fit, Cancel, Apply" and nothing else
    And the browser draws the frame to move where it was
    When I tap the framing's "+" handle on the top in the browser
    Then the browser's bar shows the grid "1 × 2" beside Overlap
