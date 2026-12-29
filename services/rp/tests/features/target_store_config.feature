Feature: Target store configuration
  rp checks the numbers of its `target_store` block as it reads them and
  refuses, at load, one it cannot honour, naming the field (rp.md § Target
  Store → Configuration). A target whose own `scheduling` leaves a field
  out takes `target_store.default_scheduling`'s, which holds to the range
  a target's own does: `min_altitude_degrees` in [-90, 90] and
  `meridian_window_hours` in [0, 12].

  Scenario Outline: rp refuses a default scheduling number out of its range
    Given an rp config whose target-store default scheduling sets "<key>" to the JSON <value>
    When rp attempts to start
    Then rp should fail to start

    Examples:
      | key                   | value |
      | min_altitude_degrees  | 91    |
      | min_altitude_degrees  | "low" |
      | meridian_window_hours | 12.5  |

  Scenario Outline: rp starts with a default scheduling number at the edge of its range
    Given an rp config whose target-store default scheduling sets "<key>" to the JSON <value>
    When rp attempts to start
    Then rp should start successfully

    Examples:
      | key                   | value |
      | min_altitude_degrees  | 90    |
      | meridian_window_hours | 0     |
