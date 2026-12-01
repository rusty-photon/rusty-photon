@wip
Feature: Restart on request
  The driver restarts when a client asks it to: a POST to
  /service/v1/restart with an empty JSON body is accepted with 202,
  naming the process that is restarting, the one GET
  /service/v1/instance names. The service stops as a shutdown stops it,
  sending the controller nothing, and exits with code 75, the code its
  service manager starts it again on. rp's power_up restarts it this way
  at dusk.

  Scenario: A restart request ends the service with the restart code
    Given a running ap-mount service
    When a client asks the service to restart
    Then the service accepts the restart request with status 202, naming its own process
    And the service closes, then exits with code 75
