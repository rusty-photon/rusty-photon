@serial
Feature: A run's train lease
  Every run works under one of rp's train leases, so that no other
  workflow acts on its trains between two of its calls. A run started by
  POST /runs takes a lease of its own before the request answers: the
  imaging train its train_id parameter names, rp's guiding train with it
  when it guides, and the mount, under the holder "session-runner run
  <session_id>". It releases the lease when it ends. An acquire rp
  refuses, because another workflow holds one of those trains or the
  mount, answers 409 carrying rp's refusal, and nothing runs. The engine
  passes the lease's id on every call whose tool takes one; a document
  that names lease_id itself fails validation.

  When the lease ends under the run, the run takes it again with a fresh
  id: after the unsafe transition, an rp restart or an idle end. A lease
  an operator released by its handle ends the run as failed, carrying
  the release.

  The fixture document lease_train_loop (tests/fixtures/workflows/)
  captures 2s frames through the imaging train it names until its
  session.frames counter reaches its plan.

  Scenario: A run takes a lease on its train and the mount for its length, and gives it back when it ends
    Given a running Alpaca simulator
    And rp is running with a camera in imaging train "main" and session-runner running "lease_train_loop" for 3 frames
    When a run is started
    Then rp lists one train lease held by the run on train "main", claiming the mount, within 10 seconds
    And the run ends within 60 seconds
    And the run should report "complete"
    And rp lists no train lease within 10 seconds

  Scenario: A run whose train another workflow's lease holds is refused with 409, naming that lease, and nothing runs
    Given a running Alpaca simulator
    And rp is running with a camera in imaging train "main" and session-runner running "lease_train_loop" for 3 frames
    And another workflow holds rp's train lease on train "main" for holder "guide-darks"
    When a run start is attempted
    Then the start is refused with status 409
    And the refusal carries "is held by lease"
    And the refusal carries "(guide-darks)"

  Scenario: An operator's release of the run's lease by its handle ends the run as failed, naming the release
    Given a running Alpaca simulator
    And rp is running with a camera in imaging train "main" and session-runner running "lease_train_loop" for 30 frames
    When a run is started
    And the run holds its train lease on train "main" within 10 seconds
    And an operator releases the run's lease by its handle
    Then the run ends within 30 seconds
    And the run should report "failed"
    And the run's error should contain "released by an operator, by its handle"

  Scenario: After the unsafe transition the run takes its lease again and goes on
    Given a running Alpaca simulator
    And a safety monitor guards the session
    And rp is running with a camera in imaging train "main" and session-runner running "lease_train_loop" for 4 frames
    When a run is started
    And the blackboard records at least 2 frames
    And the safety monitor reports unsafe
    Then the run reports "paused" within 5 seconds
    When the safety monitor reports safe again
    Then the run reports "running" within 10 seconds
    And rp lists one train lease held by the run on train "main", claiming the mount, within 10 seconds
    And the run ends within 60 seconds
    And the run should report "complete"

  Scenario: A document that names lease_id in a tool's arguments fails validation
    Given a running Alpaca simulator
    And rp is running with a camera in imaging train "main" and session-runner running "lease_named" for 1 frames
    When a run start is attempted
    Then the start is refused with status 400
    And the refusal carries "lease_id"
