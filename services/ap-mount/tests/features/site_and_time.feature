@serial
Feature: Site and clock
  The configuration's site is what an initialization tells the
  controller, and the controller's site is what clients read:
  SiteLatitude reads :Gt#, SiteLongitude :Gg# (west positive on the wire,
  east positive in ASCOM). SiteElevation is the configuration's. UTCDate
  is the controller's local date and time less its offset, and
  SiderealTime is :GS#. The setters answer NOT_IMPLEMENTED. A start that
  finds the controller's site more than 0.01 degrees from the configured
  one logs it at warn and writes nothing. A configured site is written to
  the nearest arcsecond and reads back within 1 arcsecond.

  Background:
    Given the controller is seeded with:
      | field                  | value    |
      | connections_answer     | long     |
      | site_latitude_degrees  | 31.5475  |
      | site_longitude_degrees | -99.3833 |
      | sidereal_time_hours    | 6.5      |

  Scenario: The site reads are the controller's
    Given a running ap-mount service
    And a client is connected
    Then SiteLatitude reads "31.5475"
    And SiteLongitude reads "-99.3833"
    And SiteElevation reads "400"

  Scenario: SiderealTime reads :GS#
    Given a running ap-mount service
    And a client is connected
    Then SiderealTime reads "6.5"

  Scenario Outline: Writing <property> answers NOT_IMPLEMENTED with nothing sent
    Given a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client sets <property> to "<value>"
    Then the request fails with NOT_IMPLEMENTED
    And the controller received nothing but reads since the note

    Examples:
      | property      | value                |
      | SiteLatitude  | 40.0                 |
      | SiteLongitude | -105.0               |
      | SiteElevation | 1600                 |
      | UTCDate       | 2026-12-01T12:00:00Z |

  Scenario: A site 0.01 degrees from the configured one is reported at warn and not corrected
    Given the controller is seeded with:
      | field                 | value   |
      | site_latitude_degrees | 31.5600 |
    When the service starts
    Then the service log holds a warn line naming "site"
    And the controller did not receive ":St" since the note
    And the controller did not receive ":Sg" since the note

  @wip
  Scenario: A configured site written by an initialization reads back within an arcsecond
    Given the configuration sets "mount.site.latitude_degrees" to "31.54748"
    And the configuration sets "mount.site.longitude_degrees" to "-99.38331"
    And the controller is "uninitialized and parked"
    And a running ap-mount service
    And a client is connected
    When a client calls the Action "InitializeController" with parameters:
      """
      {"source": "stored_park", "power_cycled": true, "at_pose": true}
      """
    Then the request succeeds
    And SiteLatitude reads "31.547500"
    And SiteLongitude reads "-99.383333"
