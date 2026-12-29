Feature: Planner Moon avoidance configuration
  rp reads its `planner` block as a typed object and refuses, at load, a
  configuration it cannot honour (rp.md § Moon Avoidance →
  Configuration): a `planner` key other than `min_altitude_degrees`,
  `max_sun_altitude_degrees`, `acquisition_margin` and `moon_avoidance`;
  a Moon rule missing `distance_degrees` or `width_days`, with a budget
  beside it or not, or carrying any key but those and the budget,
  `max_time_factor`; a `distance_degrees` outside [0, 180], a `width_days`
  not above 0 or a `max_time_factor` below 1; a
  `dark_sky_zenith_distance_degrees` outside [0, 90]; a `haze_hold` that is
  not a duration of at most 12 hours; and a
  `moon_avoidance.filters` key that names no slot of a configured filter
  wheel, the names goals carry. A `default` rule needs no wheel.

  A target has no Moon limit of its own: the Moon is judged per filter,
  and a target can only opt out (`scheduling.avoid_moon`). A
  `target_store.default_scheduling` that sets `min_moon_separation_degrees`
  or `max_moon_illumination_fraction` to a value fails the load, with a
  message naming `planner.moon_avoidance`; set to `null`, as rp's setup
  page writes an empty number field, each reads as unset.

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
      | moon_avoidance | {"dark_sky_zenith_distance_degrees": 91}                           |
      | moon_avoidance | {"dark_sky_zenith_distance_degrees": -1}                           |
      | moon_avoidance | {"dark_sky_zenith_distance_degrees": "high"}                       |

  Scenario Outline: rp refuses a Moon budget it cannot honour
    Given an rp config whose planner sets "moon_avoidance" to the JSON <value>
    When rp attempts to start
    Then rp should fail to start

    Examples:
      | value                                                                                  |
      | {"default": {"distance_degrees": 120, "width_days": 14, "max_time_factor": 0.99}}      |
      | {"default": {"distance_degrees": 120, "width_days": 14, "max_time_factor": "twice"}}   |
      | {"default": {"max_time_factor": 2}}                                                    |

  Scenario Outline: rp starts with a budget beside a Moon rule
    Given an rp config whose planner sets "moon_avoidance" to the JSON {"default": {"distance_degrees": 120, "width_days": 14, "max_time_factor": <budget>}}
    When rp attempts to start
    Then rp should start successfully

    Examples:
      | budget |
      | 1      |
      | 2.5    |
      | null   |

  @wip
  Scenario Outline: rp refuses a haze hold that is not a duration of at most 12 hours
    Given an rp config whose planner sets "moon_avoidance" to the JSON {"haze_hold": <value>}
    When rp attempts to start
    Then rp should fail to start

    Examples:
      | value  |
      | 30     |
      | "soon" |
      | "13h"  |

  Scenario: rp starts with a default Moon rule and no filter wheel
    Given an rp config whose planner sets "moon_avoidance" to the JSON {"default": {"distance_degrees": 120, "width_days": 14}}
    When rp attempts to start
    Then rp should start successfully

  Scenario Outline: rp starts with the Moon-down reach at either edge of its range
    Given an rp config whose planner sets "moon_avoidance" to the JSON {"default": {"distance_degrees": 120, "width_days": 14}, "dark_sky_zenith_distance_degrees": <degrees>}
    When rp attempts to start
    Then rp should start successfully

    Examples:
      | degrees |
      | 0       |
      | 90      |

  Scenario Outline: rp refuses a per-target Moon limit in the target store's default scheduling
    Given an rp config whose target-store default scheduling sets "<key>" to the JSON <value>
    When rp attempts to start
    Then rp should fail to start

    Examples:
      | key                            | value |
      | min_moon_separation_degrees    | 30    |
      | max_moon_illumination_fraction | 1.0   |

  Scenario Outline: rp starts with a per-target Moon limit set to null in the target store's default scheduling
    Given an rp config whose target-store default scheduling sets "<key>" to the JSON null
    When rp attempts to start
    Then rp should start successfully

    Examples:
      | key                            |
      | min_moon_separation_degrees    |
      | max_moon_illumination_fraction |
