@serial
Feature: A polar-alignment run under rp's train lease
  A run holds its train and the mount under one of rp's train leases,
  from its first call to rp to its last
  (docs/services/polar-align.md § The train lease). While it holds them,
  rp refuses at once every other workflow's capture through the train's
  camera and motion of the mount, naming the lease, so nothing moves the
  field between two of the run's solves but the operator's adjusters.

  The run's first call takes the lease, under the holder "polar-align",
  claiming the mount. Another workflow's lease on the train refuses it
  at once: the run ends in phase "error" with rp's refusal, which names
  that lease, and nothing has moved. The run releases its lease when it
  ends. A lease an operator released by its handle ends the run in
  phase "error", carrying the release.

  These scenarios start the same processes as the end-to-end feature:
  OmniSim, rp with the imaging train "main" on the simulator's camera,
  and polar-align, with the plate-solver stub.

  Scenario: A run holds its train and the mount under a lease of polar-align, so rp refuses another slew, and gives the lease back
    Given a running Alpaca simulator
    And a stub plate solver choreographed for an axis error of 30.0 arcminutes east and -20.0 arcminutes in altitude
    And rp is running with a camera, a mount, the stub plate solver, and the polar-align orchestrator
    When a run is started
    And the polar-align workflow reaches the "adjusting" phase
    Then rp lists a train lease held by "polar-align" on train "main", claiming the mount, within 10 seconds
    When another MCP client asks rp to slew to RA 1.0 hours, dec 80.0 degrees
    Then rp refuses that slew naming the lease of "polar-align"
    When the adjustment is finished via the REST API
    Then the polar-align run has ended
    And rp lists no train lease held by "polar-align" within 10 seconds

  Scenario: A run whose train another workflow's lease holds ends in error naming that lease, before anything moves
    Given a running Alpaca simulator
    And a stub plate solver choreographed for an axis error of 30.0 arcminutes east and -20.0 arcminutes in altitude
    And rp is running with a camera, a mount, the stub plate solver, and the polar-align orchestrator
    And the workflow "guide-darks" holds rp's train lease on train "main"
    And the mount's declination and tracking are recorded
    When a run is started
    And the polar-align workflow reaches the "error" phase
    Then the polar-align status error should mention "is held by lease"
    And the polar-align status error should mention "(guide-darks)"
    And the stub plate solver should have received no solve request
    And the mount should keep its recorded declination and tracking

  Scenario: An operator's release of the run's lease by its handle ends the run in error, naming the release
    Given a running Alpaca simulator
    And a stub plate solver choreographed for an axis error of 30.0 arcminutes east and -20.0 arcminutes in altitude
    And rp is running with a camera, a mount, the stub plate solver, and the polar-align orchestrator
    When a run is started
    And the polar-align workflow reaches the "adjusting" phase
    And an operator releases the lease of "polar-align" by its handle
    And the polar-align workflow reaches the "error" phase within 5 seconds
    Then the polar-align status error should mention "released by an operator, by its handle"
    And the polar-align status error should not mention "consecutive adjustment solves failed"
    And the polar-align run has ended
