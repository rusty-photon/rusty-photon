Feature: Doctor subcommand
  The service binary's own doctor subcommand diagnoses its config file
  read-only, judging it as a start would: the typed load, then the night
  block's checks (docs/services/doctor.md, docs/services/session-runner.md).

  Scenario: A valid config file yields a clean report
    Given this service's valid config file staged for doctor
    When the doctor subcommand runs
    Then the doctor report is clean

  Scenario: An unknown config key fails the report and is named
    Given this service's valid config file with an unknown key added
    When the doctor subcommand runs
    Then the doctor report fails naming the unknown key

  Scenario: A night block whose run names no document fails the report and is named
    Given this service's valid config file with a night block whose run names the workflow "no_such_document"
    When the doctor subcommand runs
    Then the doctor report fails naming "night.runs[0].workflow"
