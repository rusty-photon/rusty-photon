Feature: Planner Moon avoidance configuration
  rp reads its `planner` block as a typed object and refuses, at load, a
  configuration it cannot honour (rp.md § Moon Avoidance →
  Configuration): a `planner` key other than `min_altitude_degrees`,
  `max_sun_altitude_degrees` and `moon_avoidance`; a Moon rule missing
  `distance_degrees` or `width_days`, or carrying any other key; a
  `distance_degrees` outside [0, 180] or a `width_days` not above 0; and
  a `moon_avoidance.filters` key that names no slot of a configured
  filter wheel, the names goals carry. A `default` rule needs no wheel.

  The per-target Moon limits `min_moon_separation_degrees` and
  `max_moon_illumination_fraction` are retired: the Moon is judged per
  filter, and a target can only opt out (`scheduling.avoid_moon`). The
  target store's `default_scheduling` refuses them as unknown keys.

  # These configs name no filter wheel.
  Scenario Outline: rp refuses a Moon avoidance block it cannot honour
    Given an rp config whose planner sets "<key>" to the JSON <value>
    When rp attempts to start
    Then rp should fail to start

    Examples:
      | key            | value                                                              |
      | moon_avoidance | {"filters": {"Ha": {"distance_degrees": 60, "width_days": 7}}}     |
      | moon_avoidance | {"default": {"distance_degrees": 181, "width_days": 14}}           |
      | moon_avoidance | {"default": {"distance_degrees": 120, "width_days": 0}}            |
      | moon_avoidance | {"default": {"distance_degrees": 120}}                             |
      | moon_avoidance | {"default": {"distance_degrees": 120, "width_days": 14, "x": 1}}   |
      | moon_avoidence | {"default": {"distance_degrees": 120, "width_days": 14}}           |

  Scenario: rp starts with a default Moon rule and no filter wheel
    Given an rp config whose planner sets "moon_avoidance" to the JSON {"default": {"distance_degrees": 120, "width_days": 14}}
    When rp attempts to start
    Then rp should start successfully

  Scenario Outline: rp refuses a retired Moon limit in the target store's default scheduling
    Given an rp config whose target-store default scheduling sets "<key>" to the JSON <value>
    When rp attempts to start
    Then rp should fail to start

    Examples:
      | key                            | value |
      | min_moon_separation_degrees    | 30    |
      | max_moon_illumination_fraction | 1.0   |
