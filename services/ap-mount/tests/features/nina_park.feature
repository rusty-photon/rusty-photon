@serial
Feature: N.I.N.A.'s Astro-Physics park through CommandString
  N.I.N.A.'s Astro-Physics Tools park sends raw controller commands
  through CommandString, each a separate call without a terminator: the
  opening :Q, :RD0.00000, :RT9, :SM0:00, :Sd, :Sh, :MS; a wait on Slewing;
  the closing :RT9, :Q, :Q, :KA. CommandString translates it into the
  driver's own guarded Park, limited to Park 0 (in place) to Park 5, and
  passes nothing through. The held hour angle is matched to a pose's
  within nina_park.hour_angle_window_seconds (1 s), compared as sent and
  never folded, and the declination within
  nina_park.declination_window_degrees (0.5). The replies are what the
  controller would answer: 1 to :Sd, :Sh and :RD0.00000, 0 to an accepted
  :MS, an empty string to the rest. An :MS whose park is refused answers
  the park's error, and the closing :KA answers it again with nothing
  sent; so does a closing after a park that was aborted or superseded.
  The closing of a park that ended parked is the driver's park in place,
  which sends nothing to a mount still parked. The strings are the plugin's own: Park 1's hour angle unsigned,
  Park 4's signed, the declinations of Parks 1, 4 and 5 to the whole
  arcsecond. Anything outside the plugin's park
  answers INVALID_VALUE with nothing sent. CommandBlind and CommandBool
  answer NOT_IMPLEMENTED.

  Background:
    Given the configuration sets "mount.site.latitude_degrees" to "31.5"
    And the controller is seeded with:
      | field                   | value |
      | connections_answer      | long  |
      | slew_degrees_per_second | 30.0  |
      | site_latitude_degrees   | 31.5  |

  Scenario Outline: Park <n> from an unparked mount becomes the driver's park to park_<n>
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When N.I.N.A. sends its park opening with declination "<dec>" and hour angle "<ha>"
    Then the answers were:
      | command    | answer |
      | :Q         |        |
      | :RD0.00000 | 1      |
      | :RT9       |        |
      | :SM0:00    |        |
      | :Sd<dec>   | 1      |
      | :Sh<ha>    | 1      |
      | :MS        | 0      |
    And the controller received, in order, since the note:
      | frame            |
      | :RT9#            |
      | :Sd              |
      | :Sh<driver_ha>#  |
      | :MS#             |
    When the park ends
    And N.I.N.A. sends its park closing
    Then the request succeeds
    And the controller is now "parked"

    Examples:
      | n | dec          | ha           | driver_ha    |
      | 1 | +58*30:00    | 11:59:59.80  | +11:59:59.80 |
      | 2 | +00*00:00.0  | -06:00:00.00 | -06:00:00.00 |
      | 3 | +89*59:59.0  | -06:00:00.00 | -06:00:00.00 |
      | 4 | -58*30:00    | +00:00:00.20 | +00:00:00.20 |
      | 5 | +58*30:00    | -11:59:59.80 | -11:59:59.80 |

  Scenario: Park 3 from a mount parked there succeeds with nothing sent
    Given the controller is "parked"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When N.I.N.A. sends its park opening with declination "+89*59:59.0" and hour angle "-06:00:00.00"
    And N.I.N.A. sends its park closing
    Then the request succeeds
    And the controller received nothing but reads since the note

  Scenario: Park 0 parks in place
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When N.I.N.A. sends its park closing
    Then the request succeeds
    And the controller received, in order, since the note:
      | frame |
      | :RT9# |
      | :KA#  |
    And the controller is now "parked"

  Scenario: Park 0 after an Unpark parks in place, not as the closing of the earlier park
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And N.I.N.A. sends its park opening with declination "+89*59:59.0" and hour angle "-06:00:00.00"
    And the park ends
    And a client calls Unpark
    And the command log is noted
    When N.I.N.A. sends its park closing
    Then the request succeeds
    And the controller received, in order, since the note:
      | frame |
      | :RT9# |
      | :KA#  |
    And AtPark reads "true"

  Scenario: A closing after an AbortSlew of the translated park answers the abort and parks nothing
    Given the controller is seeded with:
      | field                   | value |
      | slew_degrees_per_second | 1.0   |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And N.I.N.A. sends its park opening with declination "+89*59:59.0" and hour angle "-06:00:00.00"
    And a client calls AbortSlew
    And the command log is noted
    When N.I.N.A. sends its park closing
    Then the request fails with INVALID_OPERATION
    And the error names "abort"
    And the controller did not receive ":KA#" since the note
    And AtPark reads "false"

  Scenario: Park 0 on an uninitialized controller is refused, nothing sent
    Given the controller is "uninitialized and still"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When N.I.N.A. sends its park closing
    Then the request fails with INVALID_OPERATION
    And the controller received nothing but reads since the note

  Scenario: A closing :KA after a refused park answers the park's error and sends no park in place
    Given the controller is seeded with:
      | field       | value           |
      | goto_answer | refuse_silently |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When N.I.N.A. sends its park opening with declination "+89*59:59.0" and hour angle "-06:00:00.00"
    And N.I.N.A. sends its park closing
    Then the request fails with INVALID_OPERATION
    And the controller did not receive ":KA#" since the note

  Scenario: A translated park to another pose is superseded by a Park to the configured pose
    Given the controller is seeded with:
      | field                   | value |
      | slew_degrees_per_second | 1.0   |
    And the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And N.I.N.A. sends its park opening with declination "+00*00:00.0" and hour angle "-06:00:00.00"
    And the command log is noted
    When a client calls Park
    Then the request succeeds
    And the controller received ":Sd+89*59:00.0#" since the note
    And the service log holds a info line naming "superseded"

  Scenario: An hour angle outside every pose's window answers INVALID_VALUE, nothing sent
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When N.I.N.A. sends its park opening with declination "+58*30:00.0" and hour angle "11:59:57.00"
    Then the last answer was INVALID_VALUE
    And the controller received nothing but reads since the note

  Scenario Outline: The string <string> outside the plugin's park answers INVALID_VALUE, nothing sent
    Given the controller is "unparked and tracking"
    And a running ap-mount service
    And a client is connected
    And the command log is noted
    When a client sends the CommandString "<string>"
    Then the request fails with INVALID_VALUE
    And the controller received nothing but reads since the note

    Examples:
      | string   |
      | :PO      |
      | :RT2     |
      | :Mn500   |
      | :SL21:00:00 |
      | :GOS     |

  Scenario: CommandBlind and CommandBool answer NOT_IMPLEMENTED
    Given a running ap-mount service
    And a client is connected
    When a client sends the CommandBlind ":Q"
    Then the request fails with NOT_IMPLEMENTED
    When a client sends the CommandBool ":Q"
    Then the request fails with NOT_IMPLEMENTED
