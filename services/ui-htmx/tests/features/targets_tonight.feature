Feature: Tonight on the targets list
  The targets list draws each target's night from rp's get_night (rp.md
  § The Night): its windows above its altitude floor in the dark, how near
  the Moon comes, and the goals the Moon holds back. Tonight's order puts the
  targets by when their windows open, and chips, a search and a sort choose
  what the list draws, each answer as chosen. A light frame's start shows the
  Imaging now pill on its target's row, live from rp's events
  (docs/services/ui-htmx.md § The inbox page, § Imaging now).

  rp's site is at latitude 47.6° north, where a target at Dec +88° or +89°
  stands above its floor all night and one at Dec -80° never rises, so
  what each row draws holds whatever the date the suite runs on. The windows,
  the Moon and the holds are checked against rp's own get_night.

  Scenario: Each row draws the windows and the Moon rp's night gives its target
    Given a running rp orchestrator whose rig offers the filters "Luminance, Ha, OIII", binnings up to 2 and the readout modes "PhotoGraphic DSO 16BIT, High Gain Mode 16BIT"
    And I have added the active target "Polar Field" at Dec 89 with these goals:
      | filter    | binning | exposure | frames |
      | Luminance | 1x1     | 5m       | 30     |
      | Ha        | 1x1     | 5m       | 30     |
    And I have added the active target "Deep South" at Dec -80 with these goals:
      | filter    | binning | exposure | frames |
      | Luminance | 1x1     | 5m       | 30     |
    And a BFF pointed at rp
    When I open the targets page
    Then the row of "polar-field" draws each window rp's night gives it, in UTC
    And the row of "polar-field" reads the Moon as rp's night gives it
    And each goal line of "polar-field" marks the Moon's hold as rp's night gives it
    And the row of "deep-south" reads "Not up tonight"
    And the targets head names the zone "UTC"

  Scenario: Without a site rp gives no night, and the list draws without it, saying why
    Given a running rp orchestrator with no site
    And I have added the active target "Polar Field"
    And a BFF pointed at rp
    When I open the targets page
    Then the targets head says "Tonight is unknown"
    And the row of "polar-field" draws no night
    And the active section contains "Polar Field"

  Scenario: Tonight's order puts the targets up tonight first, then those not up, then complete ones
    Given a running rp orchestrator whose rig offers the filters "Luminance, Ha, OIII", binnings up to 2 and the readout modes "PhotoGraphic DSO 16BIT, High Gain Mode 16BIT"
    And I have added the active target "Zeta Polar" at Dec 89 with these goals:
      | filter    | binning | exposure | frames |
      | Luminance | 1x1     | 5m       | 30     |
    And I have added the active target "Alpha South" at Dec -80 with these goals:
      | filter    | binning | exposure | frames |
      | Luminance | 1x1     | 5m       | 30     |
    And I have added the active target "Mid Polar" at Dec 88 with these goals:
      | filter    | binning | exposure | frames |
      | Luminance | 1x1     | 5m       | 30     |
    And I have added the active target "Beta Done" at Dec 88 with these goals:
      | filter    | binning | exposure | frames |
      | Luminance | 1x1     | 5m       | 2      |
    And the data directory holds 2 frames of "beta-done" in filter "Luminance" binning "1x1" exposing "5m"
    And a BFF pointed at rp
    When I open the targets page
    Then the active section lists "Mid Polar, Zeta Polar, Alpha South, Beta Done"
    When I ask for the targets list "?sort=name"
    Then the active section lists "Alpha South, Beta Done, Mid Polar, Zeta Polar"
    And the targets list names its address "/targets?sort=name"

  Scenario: The chips keep the targets they name, and the search those whose names hold its text
    Given a running rp orchestrator whose rig offers the filters "Luminance, Ha, OIII", binnings up to 2 and the readout modes "PhotoGraphic DSO 16BIT, High Gain Mode 16BIT"
    And I have added the active target "Polar Field" at Dec 89 with these goals:
      | filter    | binning | exposure | frames |
      | Luminance | 1x1     | 5m       | 30     |
    And I have added the active target "Deep South" at Dec -80 with these goals:
      | filter    | binning | exposure | frames |
      | Luminance | 1x1     | 5m       | 30     |
    And I have added the active target "Polar Done" at Dec 88 with these goals:
      | filter    | binning | exposure | frames |
      | Luminance | 1x1     | 5m       | 2      |
    And the data directory holds 2 frames of "polar-done" in filter "Luminance" binning "1x1" exposing "5m"
    And I have added the pending target "Polar Import" at Dec 88 with these goals:
      | filter    | binning | exposure | frames |
      | Ha        | 1x1     | 5m       | 30     |
    And a BFF pointed at rp
    When I ask for the targets list "?show=tonight"
    Then the targets list shows "Polar Import, Polar Field"
    When I ask for the targets list "?show=complete"
    Then the targets list shows "Polar Done"
    When I ask for the targets list "?show=review"
    Then the targets list shows "Polar Import"
    And the targets list draws no active section
    When I ask for the targets list "?q=SOUTH"
    Then the targets list shows "Deep South"
    And the targets list names its address "/targets?q=SOUTH"

  Scenario: Activate answers the list as the controls chose it
    Given a running rp orchestrator whose rig offers the filters "Luminance, Ha, OIII", binnings up to 2 and the readout modes "PhotoGraphic DSO 16BIT, High Gain Mode 16BIT"
    And I have added the pending target "Polar Import" at Dec 88 with these goals:
      | filter    | binning | exposure | frames |
      | Ha        | 1x1     | 5m       | 30     |
    And I have added the pending target "Deep Import" at Dec -80 with these goals:
      | filter    | binning | exposure | frames |
      | Ha        | 1x1     | 5m       | 30     |
    And a BFF pointed at rp
    When I press the activate button of "polar-import" with the controls at "show=review&q=import"
    Then the targets list shows "Deep Import"
    And the targets list names its address "/targets?show=review&q=import"

  # A reader that connects with no light frame in rp's history first gets
  # the empty style, which takes away a pill a dropped connection left.
  #
  # The scenarios with an Alpaca simulator run alone: they share one OmniSim
  # and its one camera, where an exposure one scenario starts takes away the
  # frame another's rp has yet to download (docs/skills/testing.md § 5.5).
  @serial
  Scenario: A light frame's start shows its target's pill; a flat changes nothing; another target's moves it
    Given a running Alpaca simulator
    And a running rp orchestrator whose camera is on the simulator
    And I have added the active target "Polar Field"
    And I have added the active target "Second Field"
    And a BFF pointed at rp
    And a reader on the targets list's imaging stream
    When rp captures a 100 ms "Light" frame of "polar-field"
    Then the imaging stream shows the pill on the row of "polar-field"
    When rp captures a 100 ms "Flat" frame of "second-field"
    And rp captures a 100 ms "Light" frame of "second-field"
    Then the imaging stream shows the pill on the row of "second-field"
    And the imaging stream showed no pill, then the pill on "polar-field", then on "second-field", and nothing else

  @serial
  Scenario: A reader that connects after the frame started rebuilds the pill from rp's history
    Given a running Alpaca simulator
    And a running rp orchestrator whose camera is on the simulator
    And I have added the active target "Polar Field"
    And a BFF pointed at rp
    When rp captures a 100 ms "Light" frame of "polar-field"
    And a reader on the targets list's imaging stream
    Then the imaging stream shows the pill on the row of "polar-field"

  @browser @serial
  Scenario: In a real browser, the pill shows on the row being imaged and stays through a chip's redraw
    Given a running Alpaca simulator
    And a running rp orchestrator whose camera is on the simulator
    And I have added the active target "Polar Field"
    And I have added the active target "Second Field"
    And a BFF pointed at rp
    When I open the targets page in a browser
    And rp captures a 100 ms "Light" frame of "polar-field"
    Then the browser shows the Imaging now pill on "polar-field" alone
    When I choose the browser's "Mosaics" chip and then its "All" chip
    Then the browser shows the Imaging now pill on "polar-field" alone
    And the browser's address is "/targets"

  @browser
  Scenario: In a real browser, the list's times and zone are the browser's
    Given a running rp orchestrator whose rig offers the filters "Luminance, Ha, OIII", binnings up to 2 and the readout modes "PhotoGraphic DSO 16BIT, High Gain Mode 16BIT"
    And I have added the active target "Polar Field" at Dec 89 with these goals:
      | filter    | binning | exposure | frames |
      | Luminance | 1x1     | 5m       | 30     |
    And a BFF pointed at rp
    When I open the targets page in a browser
    Then the browser shows each of the list's times in its own zone, and names the zone
