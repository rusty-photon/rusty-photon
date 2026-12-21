Feature: Framing a target on the sky
  The review page loads the sky as a fragment once the page has rendered:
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

  The sky-survey-camera these scenarios run renders its frames from a stub
  of NASA SkyView, so no scenario reaches SkyView. The rig's imaging train
  "main" is rig2's: 530 mm with a camera of 9576 by 6384 pixels of 3.76 µm,
  a field of 3.89° by 2.59°, its camera mounted at 351.5° and no rotator.

  Scenario: The frame is drawn at the train's angle on a survey image taken at the target's centre
    Given a running rp orchestrator whose imaging train "main" at 530 mm has a camera of 9576 by 6384 pixels of 3.76 µm mounted at 351.5 degrees
    And I have added the pending target "M 31" at RA 0.7 hours Dec 41.25 degrees with position angle 30
    And a sky-survey-camera of 400 by 300 pixels of 10 µm at 43 mm
    And a BFF pointed at rp and at the sky-survey-camera
    When I open the review page for "m-31"
    Then the review page loads its sky from "/targets/m-31/sky" when it loads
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
    And the sky's caption reads "Survey image, 5.33° × 4.00° · main 3.89° × 2.59° at 351.5°, no rotator"
    And the sky offers no Retry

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
