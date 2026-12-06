@serial
Feature: Setup pages
  The driver configures itself through the two pages the Alpaca
  Management API defines: /setup holds the transport (the kind selector,
  the chosen kind's fields and the timings), the server and the security
  sections and the device list; /setup/v1/telescope/0/setup holds the
  mount section, the park pose a dropdown of park_1 to park_5, and links
  to the controller page. A save edits configuration and nothing else: it
  sends nothing to the controller, and a change of a field reloads the
  service in process. The rules that span fields refuse a save that
  breaks them, naming the fields.

  Scenario: The mount's page offers the park pose as a dropdown and links to the controller page
    Given a running ap-mount service
    When I open the setup page of device "telescope" 0
    Then the page shows a dropdown named "mount.park.position" offering "park_1, park_2, park_3, park_4, park_5" with "park_3" chosen
    And the page shows an input named "mount.name" with value "AstroPhysics GTO Mount"
    And the field "mount.park.resume_after_power_cut" has the hint "Your standing word"
    And the field "mount.watchdog.enabled" has the hint "Stays off"
    And the page links to the controller page

  Scenario: A save sends nothing to the controller and reloads the service
    Given a running ap-mount service
    And the bound port is pinned in the configuration file so a reload keeps the address
    And the command log is noted
    When I submit the setup page of device "telescope" 0 setting "mount.settle_after_slew" to "2s"
    Then the page reports the configuration was saved and the service is reloading
    And the reload has carried its handshake
    And no frame since the note writes the site, the time, a tracking rate or a park-off
    And no frame since the note ends the park of a parked mount

  Scenario: A save whose polling interval leaves the safety-work stall under three intervals is refused, naming the field
    Given a running ap-mount service
    When I submit the server setup page setting "transport:tcp.polling_interval" to "2s"
    Then the page reports the submitted values were rejected naming "mount.safety_work_stall"

  Scenario: A save outside a field's range is refused, naming the field
    Given a running ap-mount service
    When I submit the setup page of device "telescope" 0 setting "mount.safety_work_stall" to "1s"
    Then the page reports the submitted values were rejected naming "mount.safety_work_stall"

  Scenario: The server page holds the transport and links to the mount's page, which holds its identity
    Given a running ap-mount service
    When I open the server setup page
    Then the page shows an input named "transport:tcp.host" with value "simulator.invalid"
    And the page links to the setup page of device "telescope" 0
    When I open the setup page of device "telescope" 0
    Then the page shows an input named "mount.unique_id" with value "5f0a3b8e-6c1d-4e2f-9a7b-1c2d3e4f5a6b"

  # Stage A8: the guard's tables are file-only, drawn with their entries,
  # and a single value a table replaces is labelled unused.

  @wip
  Scenario: The mount's page shows the horizon profile read-only with its points
    Given the configuration sets "mount.guard.horizon" to:
      """
      [
        { "azimuth_degrees": 0.0, "altitude_degrees": 10.0 },
        { "azimuth_degrees": 120.0, "altitude_degrees": 25.0 }
      ]
      """
    And a running ap-mount service
    When I open the setup page of device "telescope" 0
    Then the page shows no input named "mount.guard.horizon"
    And the page shows the file-only list "mount.guard.horizon" with an entry showing "120"
    And the field "mount.guard.min_altitude_degrees" has the hint "unused"

  @wip
  Scenario: A save keeps a table added to the file by hand
    Given the configuration sets "mount.guard.meridian_limits" to:
      """
      [ { "declination_degrees": 0.0, "west_hours": 1.0, "east_hours": 0.5 } ]
      """
    And a running ap-mount service
    And the bound port is pinned in the configuration file so a reload keeps the address
    When I submit the setup page of device "telescope" 0 setting "mount.settle_after_slew" to "2s"
    Then the page reports the configuration was saved and the service is reloading
    And the configuration file holds [{"declination_degrees": 0.0, "west_hours": 1.0, "east_hours": 0.5}] at "/mount/guard/meridian_limits"
