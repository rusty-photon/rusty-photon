@serial
Feature: The guide focus watch
  The guide focus watch (equipment.mount.guiding.focus_watch) turns a
  degrading HFD trend into events and never into actions. It polls the
  guider's metrics while the guider reports the state guiding and is
  idle otherwise. rp emits guide_focus_degraded, naming the guiding
  train, once the trailing median exceeds the baseline times
  degrade_ratio; a trend that holds steady fires nothing.

  The stub guider's metrics report fresh frames at one flat HFD unless
  a scenario gives it a script. A script names the HFD of every frame
  in one metrics answer after another, and its last value goes on for
  every answer after it.

  Scenario: A stable HFD trend never fires the watch
    Given a stub guider in state "guiding"
    And the stub guider serves the HFD script "2.0"
    And a test webhook receiver subscribed to the events "guide_focus_degraded"
    And rp is running with a guide focus watch of window 3 and poll interval "250ms"
    Then no "guide_focus_degraded" event arrives within 3000 ms

  Scenario: The guide focus watch turns a degrading HFD trend into an event naming the guiding train
    Given a running Alpaca simulator
    And a stub guider in state "guiding"
    And the stub guider serves the HFD script "2.0,3.0"
    And a test webhook receiver subscribed to the events "guide_focus_degraded"
    And rp is running with guiding train "guide" and a guide focus watch of window 3 and poll interval "250ms"
    Then the test webhook receiver should receive a "guide_focus_degraded" event
    And the "guide_focus_degraded" event payload field "train_id" should be "guide"
    And the "guide_focus_degraded" event payload should contain a "baseline_hfd"
    And the "guide_focus_degraded" event payload should contain a "current_hfd"

  Scenario: The guide focus watch is idle while the guider is not guiding
    Given a running Alpaca simulator
    And a stub guider in state "paused"
    And the stub guider serves the HFD script "2.0,3.0"
    And a test webhook receiver subscribed to the events "guide_focus_degraded"
    And rp is running with guiding train "guide" and a guide focus watch of window 3 and poll interval "250ms"
    Then no "guide_focus_degraded" event arrives within 3000 ms
