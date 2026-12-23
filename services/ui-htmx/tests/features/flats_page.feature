Feature: Flat training page
  /flats is the operator surface for calibrator-flats' store: for each
  optical train with a cover calibrator, the exposure and panel
  brightness calibrator-flats has learned for every filter at every
  binning and set of camera settings, each record judged against the
  train's camera. The records are grouped by binning, readout mode, gain
  and offset, a group with no readout mode first; each group is headed
  by its settings, a null setting named as "no readout mode", "no gain"
  or "no offset", and lists its records by filter. Each group offers
  Delete all and each record Delete, which call calibrator-flats'
  delete_flat_training through rp and answer the refreshed page with a
  banner naming what went, or the provider's refusal. A train without a
  cover calibrator takes no panel flats and is not listed. Every read
  and delete rides rp's MCP endpoint, where rp serves calibrator-flats'
  tools from its catalog, so an rp with no calibrator-flats registered
  answers the page with the unavailable card.

  Each train also carries a training form: a binning, a readout mode
  (blank for none), a gain and an offset (blank for none), and the
  wheel's filters as checkboxes. Retrain on a group, or a pick for a
  setting the active goals use, fills the form. Train starts
  calibrator-flats' train_flats in the background under a train lease of
  the BFF's own, powering up the train's outputs that read off and back
  down afterwards; the status card answers at once, polls every two
  seconds while the training runs, and names what was trained when it
  finishes. A lease another workflow holds on the train refuses the
  training, and nothing moves. The page's posts are accepted only from
  the page itself.

  These scenarios run rp with train "main" — a camera listing the
  readout modes DSO and HGM, a filter wheel holding B, G, R and L, and a
  cover calibrator — and train "guide", a camera alone, every device at
  an address nothing answers on, so rp cannot read the camera and every
  record's status is unknown. calibrator-flats' store is seeded before
  it starts; a dash in a seeded record's setting is null. The training
  scenario runs train "main" on the Alpaca simulator instead, whose
  camera has the one readout mode Default and neither a gain nor an
  offset, and whose wheel holds Luminance, Red, Green and Blue.

  Scenario: Each train with a cover calibrator lists its records grouped by binning and settings
    Given calibrator-flats holds these flat training records for train "main":
      | filter | binning | readout_mode | gain | offset |
      | B      | 1x1     | -            | 30   | 30     |
      | G      | 1x1     | -            | 30   | 30     |
      | B      | 1x1     | DSO          | 30   | 30     |
    And a running rp with the flats trains and calibrator-flats registered
    And a BFF pointed at rp
    When I open the flats page
    Then the flats page lists train "main"
    And the flats page does not list train "guide"
    And train "main" shows 2 groups
    And group 1 of train "main" is headed "1x1 · no readout mode · gain 30 · offset 30"
    And group 1 of train "main" lists the filters "B, G"
    And group 2 of train "main" is headed "1x1 · DSO · gain 30 · offset 30"
    And group 2 of train "main" lists the filters "B"
    And every record of train "main" has the status "unknown"
    And the camera line of train "main" mentions "could not be read"
    And the rendered output matches the "flats_grouped" snapshot

  Scenario: Delete all of a group removes every record at its settings and keeps the other group
    Given calibrator-flats holds these flat training records for train "main":
      | filter | binning | readout_mode | gain | offset |
      | B      | 1x1     | -            | 30   | 30     |
      | G      | 1x1     | -            | 30   | 30     |
      | B      | 1x1     | DSO          | 30   | 30     |
    And a running rp with the flats trains and calibrator-flats registered
    And a BFF pointed at rp
    When I open the flats page
    And I press Delete all of group 1 of train "main"
    Then the flats banner says "Deleted train main's flat training at 1x1 · no readout mode · gain 30 · offset 30: B, G"
    And train "main" shows 1 group
    And group 1 of train "main" is headed "1x1 · DSO · gain 30 · offset 30"
    And calibrator-flats lists 1 record for train "main"

  Scenario: Delete of a record removes that filter's record alone
    Given calibrator-flats holds these flat training records for train "main":
      | filter | binning | readout_mode | gain | offset |
      | B      | 1x1     | DSO          | 30   | 30     |
      | G      | 1x1     | DSO          | 30   | 30     |
    And a running rp with the flats trains and calibrator-flats registered
    And a BFF pointed at rp
    When I open the flats page
    And I press Delete of filter "G" in group 1 of train "main"
    Then the flats banner says "Deleted train main's flat training at 1x1 · DSO · gain 30 · offset 30: G"
    And the answer pushes no address
    And group 1 of train "main" lists the filters "B"
    And calibrator-flats lists 1 record for train "main"

  # A train that took flats without a wheel and then through one keeps
  # both records at the same settings, in one group.
  Scenario: Delete of a filterless record removes it alone
    Given calibrator-flats holds these flat training records for train "main":
      | filter | binning | readout_mode | gain | offset |
      | -      | 1x1     | DSO          | 30   | 30     |
      | B      | 1x1     | DSO          | 30   | 30     |
    And a running rp with the flats trains and calibrator-flats registered
    And a BFF pointed at rp
    When I open the flats page
    And I press Delete of the filterless record in group 1 of train "main"
    Then the flats banner says "Deleted train main's flat training at 1x1 · DSO · gain 30 · offset 30: —"
    And group 1 of train "main" lists the filters "B"
    And calibrator-flats lists 1 record for train "main"

  Scenario: A delete of a record already gone shows the provider's refusal
    Given calibrator-flats holds these flat training records for train "main":
      | filter | binning | readout_mode | gain | offset |
      | B      | 1x1     | DSO          | 30   | 30     |
    And a running rp with the flats trains and calibrator-flats registered
    And a BFF pointed at rp
    When I open the flats page
    And the flat training of train "main" at readout mode "DSO", gain 30 and offset 30 is deleted over MCP
    And I press Delete of filter "B" in group 1 of train "main"
    Then the flats error banner mentions "train 'main' has no flat record for B at 1x1, readout mode DSO, gain 30, offset 30"
    And train "main" says it has no flat training yet

  Scenario: A train with no records says it has no flat training yet
    Given a running rp with the flats trains and calibrator-flats registered
    And a BFF pointed at rp
    When I open the flats page
    Then train "main" says it has no flat training yet

  Scenario: An rp without a train that has a cover calibrator shows the empty card
    Given a running rp whose only train has no cover calibrator and calibrator-flats registered
    And a BFF pointed at rp
    When I open the flats page
    Then the flats page says no optical train has a cover calibrator

  Scenario: An rp without calibrator-flats registered shows the unavailable card
    Given a running rp with the flats trains and no calibrator-flats registered
    And a BFF pointed at rp
    When I open the flats page
    Then the flats page shows the unavailable card naming "calibrator-flats"

  Scenario: Retrain fills the training form with the group's settings and filters
    Given calibrator-flats holds these flat training records for train "main":
      | filter | binning | readout_mode | gain | offset |
      | B      | 1x1     | DSO          | 30   | 30     |
      | G      | 1x1     | DSO          | 30   | 30     |
    And a running rp with the flats trains and calibrator-flats registered
    And a BFF pointed at rp
    When I open the flats page
    And I press Retrain of group 1 of train "main"
    Then the training form of train "main" is set to binning "1x1", readout mode "DSO", gain "30" and offset "30"
    And the training form of train "main" has the filters "B, G" checked

  Scenario: A setting the active goals use is offered as a pick that fills the form
    Given calibrator-flats holds these flat training records for train "main":
      | filter | binning | readout_mode | gain | offset |
      | L      | 1x1     | HGM          | 26   | 30     |
    And a running rp with the flats trains and calibrator-flats registered
    And the active target "M 31" has goals in L and R at readout mode "HGM", gain 26 and offset 30
    And a BFF pointed at rp
    When I open the flats page
    Then train "main" offers the pick "1x1 · HGM · gain 26 · offset 30: L, R (1 of 2 untrained)"
    When I press the pick "1x1 · HGM · gain 26 · offset 30" of train "main"
    Then the training form of train "main" is set to binning "1x1", readout mode "HGM", gain "26" and offset "30"
    And the training form of train "main" has the filters "R, L" checked

  Scenario: A training post from another site is refused and starts nothing
    Given a running rp with the flats trains and calibrator-flats registered
    And a BFF pointed at rp
    When a page on another site posts a training of train "main"
    Then the answer is 403
    And no training has run

  Scenario: A training while another workflow's lease holds the train fails naming that lease
    Given a running rp with the flats trains and calibrator-flats registered
    And another workflow holds a train lease on "main" as "night: tonight"
    And a BFF pointed at rp
    When I open the flats page
    And I train flats for train "main" at binning "1x1", readout mode "DSO", gain "30" and offset "30" through "L"
    Then the training finishes within 60 seconds
    And the training card says the training failed, mentioning "night: tonight"

  # The one scenario here that starts OmniSim runs alone, so no other
  # scenario's per-scenario device reset lands while it trains.
  @serial
  Scenario: A training from the form trains the chosen filter, and the page then lists it
    Given a running Alpaca simulator
    And a running rp with train "main" on the simulator and calibrator-flats registered with tolerance 1.0
    And a BFF pointed at rp
    When I open the flats page
    And I train flats for train "main" at binning "1x1", readout mode "Default", gain "" and offset "" through "Luminance"
    Then the training card says the training is running
    And the training finishes within 180 seconds
    And the training card names "Luminance" trained
    When I open the flats page
    Then group 1 of train "main" is headed "1x1 · Default · no gain · no offset"
    And group 1 of train "main" lists the filters "Luminance"
