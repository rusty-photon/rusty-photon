Feature: Doctor subcommand
  The service binary's own doctor subcommand diagnoses its config file
  read-only through the same typed load path a start would use, the
  rules that span fields included (docs/services/doctor.md,
  docs/services/ap-mount.md). It opens no link to the controller: the
  valid file names a host that does not resolve.

  Scenario: A valid config file yields a clean report
    Given this service's valid config file staged for doctor
    When the doctor subcommand runs
    Then the doctor report is clean

  Scenario: An unknown config key fails the report and is named
    Given this service's valid config file with an unknown key added
    When the doctor subcommand runs
    Then the doctor report fails naming the unknown key

  Scenario: A rule that spans fields fails the report and names the field
    Given this service's valid config file with the polling interval at "2s" staged for doctor
    When the doctor subcommand runs
    Then the doctor report fails naming "mount.safety_work_stall"
