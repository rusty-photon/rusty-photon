@wip @serial
Feature: Pier side
  SideOfPier is :pS#, in the convention Astro-Physics calls mandated by
  ASCOM: East is pierEast, the normal pointing state, and West is
  pierWest, through the pole, with no inversion. rig2's mount at Park 3,
  east of the meridian with the counterweight down, reads West.
  DestinationSideOfPier is the side the controller takes for the target:
  pierWest for a target east of its meridian, pierEast for one west of
  it, the meridian moved by a meridian delay where the driver can read
  one. Writing SideOfPier answers NOT_IMPLEMENTED.

  Background:
    Given the controller is seeded with:
      | field               | value |
      | connections_answer  | long  |
      | sidereal_time_hours | 6.0   |

  Scenario Outline: :pS# reading <reply> is SideOfPier <side>
    Given the controller is seeded with:
      | field     | value     |
      | mount     | tracking  |
      | pier_side | <reply>   |
    And a running ap-mount service
    And a client is connected
    Then SideOfPier reads "<side>"

    Examples:
      | reply | side |
      | east  | East |
      | west  | West |

  Scenario Outline: The destination of a target <where> the meridian is <side>
    Given a running ap-mount service
    And a client is connected
    When a client asks DestinationSideOfPier for right ascension <ra> h and declination 20.0 degrees
    Then the answer is "<side>"

    Examples:
      | where   | ra  | side |
      | east of | 8.0 | West |
      | west of | 4.0 | East |

  Scenario: Coordinates out of range are refused
    Given a running ap-mount service
    And a client is connected
    When a client asks DestinationSideOfPier for right ascension 25.0 h and declination 20.0 degrees
    Then the request fails with INVALID_VALUE

  Scenario: Writing SideOfPier answers NOT_IMPLEMENTED
    Given a running ap-mount service
    And a client is connected
    When a client sets SideOfPier to "East"
    Then the request fails with NOT_IMPLEMENTED
