@serial
Feature: A filter wheel whose power is cut
  A QHY filter wheel takes its 12 V from its camera's supply. When that supply
  is cut and restored, the wheel homes to its first slot, while a camera that
  stays on USB keeps its session: nothing tells qhy-camera, and a settled
  wheel answers Position from the slot it was left on (FW1). So a write of
  that slot reads the wheel first (FW9). A status that names the slot sends
  nothing. A status that names another slot, or none, finds the wheel
  elsewhere, so the write sends it back.

  Against the simulation backend the wheel has no power while a file the suite
  controls says so, and has homed to slot 0 once it says the power is back,
  whether or not anything asked the wheel while it was off. The simulated
  CFW reports a wheel without power as moving, as the Windows SDK reports a
  homing wheel. The Linux SDK's answer, and a write refused while the wheel
  has no power, are pinned by the unit tests.

  Background:
    Given the qhy-camera service running with a simulated filter wheel whose power can be cut
    And filterwheel device 0 is connected
    When I set filterwheel device 0 to position 3
    And the filter wheel move on device 0 completes

  Scenario: A write of the slot the wheel rests on leaves it there
    When I set filterwheel device 0 to position 3
    And I disconnect filterwheel device 0
    And I connect filterwheel device 0
    Then filterwheel device 0 reports Position as 3

  Scenario: A wheel that homed after its power was cut is sent back by a write of the slot it was left on
    When the power to filterwheel device 0 is cut
    And the power to filterwheel device 0 is restored
    Then filterwheel device 0 reports Position as 3
    When I set filterwheel device 0 to position 3
    And the filter wheel move on device 0 completes
    And I disconnect filterwheel device 0
    And I connect filterwheel device 0
    Then filterwheel device 0 reports Position as 3
