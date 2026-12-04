@serial
Feature: Train lease
  A train lease is a workflow's claim on the optical trains it works
  with, so that nothing else acts on them between two of its calls.
  The caller names the lease's id, a fresh one each time, and takes
  one lease for every train it needs, granted whole or refused at
  once: every device of those trains, the cameras behind a device it
  holds, and the mount when the acquire claims it. It passes the id on
  every call it makes on them and releases the lease when it ends.
  An actuating call without the id, on a device the lease holds, a
  camera it drains or the mount it claims, is refused at once with
  "is held by lease <handle> (<holder>)": rp names a lease by its
  handle, lease- and eight hex digits, and never by its id, which makes
  a call its holder's. A securing call passes every lease, and a device
  no lease holds is free. An acquire that shares a device or the mount
  claim with another lease is refused at once, naming that lease. A
  lease ends at its holder's release, at an operator's force release by
  its handle, after its idle window with no call under it, at the
  unsafe transition and at rp's shutdown, and a call that carries a
  lease no longer held is refused with "lease '<lease_id>' is not held:
  <why>". list_train_leases names every live lease by its handle.
  The power tools count as actuating on every device they reach, in
  power_switching.feature, and start_cooldown on every camera with a
  ladder. A capture under a lease through the guide camera still reads
  the guider, in guide_camera_guard.feature.

  Scenario: A granted lease names its handle, its trains, devices and cameras, and the default idle window and holder
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    When the MCP client calls "acquire_train_lease" with the JSON {"lease_id": "lease-a", "train_ids": ["main"]}
    Then the tool result at "/lease_id" should be the JSON "lease-a"
    And the train lease result's handle should be lease- and eight hex digits
    And the tool result at "/trains" should be the JSON ["main"]
    And the tool result at "/devices" should be the JSON ["main-focuser", "main-fw", "main-cam"]
    And the tool result at "/cameras" should be the JSON ["main-cam"]
    And the tool result at "/mount" should be the JSON false
    And the tool result at "/idle" should be the JSON "1m"
    And the tool result at "/holder" should be the JSON "unnamed"

  Scenario: Calls that carry the held lease run under it
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    And the MCP client holds train lease "lease-a" on train "main"
    When the MCP client calls "move_focuser" with focuser "main-focuser" to position 25100 under lease "lease-a"
    Then the train lease call should succeed
    When the MCP client calls "set_filter" with filter wheel "main-fw" and filter "Red" under lease "lease-a"
    Then the train lease call should succeed
    When the MCP client calls "capture" with camera "main-cam" for 200 ms under lease "lease-a"
    Then the train lease call should succeed

  Scenario Outline: A <tool> without the lease on a device it holds is refused at once, naming the lease's handle and holder and not its id
    Given a test webhook receiver subscribed to "exposure_started"
    And rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    And the MCP client holds train lease "lease-a" on train "main" for holder "night"
    When the MCP client calls "<tool>" with the JSON <arguments>
    Then the tool call should return an error
    And the error message should contain "<tool>: <device> in train 'main' is held by lease"
    And the error message should name lease "lease-a" by its handle and holder "night"
    And the error message should not carry the lease id "lease-a"
    And no "exposure_started" event arrives within 500 ms

    Examples:
      | tool         | arguments                                                    | device                   |
      | capture      | {"camera_id": "main-cam", "duration": "200ms"}               | camera 'main-cam'        |
      | capture      | {"train_id": "main", "duration": "200ms"}                    | camera 'main-cam'        |
      | check_camera | {"camera_id": "main-cam"}                                    | camera 'main-cam'        |
      | move_focuser | {"focuser_id": "main-focuser", "position": 25100}            | focuser 'main-focuser'   |
      | set_filter   | {"filter_wheel_id": "main-fw", "filter_name": "Red"}         | filter wheel 'main-fw'   |

  Scenario: A device no lease holds is free to a call without a lease
    Given rp is running with imaging train "main" of a focuser and a camera on the simulator and a filter wheel in no train
    And the MCP client holds train lease "lease-a" on train "main"
    When the MCP client calls "set_filter" with filter wheel "main-fw" and filter "Red"
    Then the tool call should succeed

  Scenario: A cover a lease holds refuses another caller's open_cover, and close_cover, a securing call, passes the lease
    Given rp is running with a camera and a cover calibrator on the simulator in an imaging train
    And the MCP client holds train lease "lease-a" on train "main" for holder "guide-darks"
    When the MCP client calls "open_cover" with the JSON {"calibrator_id": "flat-panel"}
    Then the tool call should return an error
    And the error message should contain "open_cover: cover calibrator 'flat-panel' in train 'main' is held by lease"
    And the error message should name lease "lease-a" by its handle and holder "guide-darks"
    When the MCP client calls "close_cover" with the JSON {"calibrator_id": "flat-panel"}
    Then the tool call should succeed
    When the MCP client calls "open_cover" with the JSON {"calibrator_id": "flat-panel", "lease_id": "lease-a"}
    Then the tool call should succeed

  Scenario: A second lease that shares a device is refused at once, naming the first lease's handle and holder
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    And the MCP client holds train lease "lease-a" on train "main" for holder "night"
    When the MCP client calls "acquire_train_lease" with the JSON {"lease_id": "lease-b", "train_ids": ["main"]}
    Then the tool call should return an error
    And the error message should contain "acquire_train_lease: focuser 'main-focuser' in train 'main' is held by lease"
    And the error message should name lease "lease-a" by its handle and holder "night"

  Scenario: A lease that claims the mount refuses another caller's mount calls, runs its own, and lets a park through
    Given rp is running with a camera on the simulator in imaging train "main" and a mount
    And the mount is unparked
    When the MCP client calls "acquire_train_lease" with the JSON {"lease_id": "lease-a", "train_ids": ["main"], "claim_mount": true, "holder": "polar-align"}
    Then the tool result at "/mount" should be the JSON true
    When the MCP client calls "set_tracking" with the JSON {"enabled": true}
    Then the tool call should return an error
    And the error message should contain "set_tracking: the mount is held by lease"
    And the error message should name lease "lease-a" by its handle and holder "polar-align"
    When the MCP client calls "set_tracking" with the JSON {"enabled": true, "lease_id": "lease-a"}
    Then the tool call should succeed
    When the MCP client calls "park" with the JSON {}
    Then the tool call should succeed

  Scenario: center_on_target without the lease, while a lease claims the mount, is refused before it captures anything
    Given a test webhook receiver subscribed to "exposure_started"
    And rp is running with a camera on the simulator in imaging train "main" and a mount
    And the MCP client holds train lease "lease-a" on train "main" claiming the mount for holder "night"
    When the MCP client calls "center_on_target" with the JSON {"train_id": "main", "ra": 10.0, "dec": 20.0, "duration": "1s", "tolerance_arcsec": 30.0, "max_attempts": 2}
    Then the tool call should return an error
    And the error message should contain "center_on_target: "
    And the error message should name lease "lease-a" by its handle and holder "night"
    And no "exposure_started" event arrives within 500 ms

  Scenario: A dither without the lease, while a lease claims the mount, is refused, naming the lease
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator and a stub guider
    And the MCP client holds train lease "lease-a" on train "main" claiming the mount for holder "night"
    When the MCP client calls "dither" with the JSON {"pixels": 3.0}
    Then the tool call should return an error
    And the error message should contain "dither: the mount is held by lease"
    And the error message should name lease "lease-a" by its handle and holder "night"
    And the stub guider should not have received a "/guiding/dither" request

  Scenario: A lease on the guiding train refuses another caller's start of guiding, its holder's start goes through, and stop_guiding passes it
    Given a running Alpaca simulator
    And a stub guider in state "idle"
    And the stub guider's camera is the simulator's camera
    And a test webhook receiver subscribed to "guide_started"
    And rp is running with guiding train "guide" of a focuser and a camera on the simulator
    And the MCP client holds train lease "lease-g" on train "guide" for holder "guide-darks"
    When the MCP client calls "start_guiding" with the JSON {}
    Then the tool call should return an error
    And the error message should contain "start_guiding: camera 'main-cam' in train 'guide' is held by lease"
    And the error message should name lease "lease-g" by its handle and holder "guide-darks"
    And the stub guider should not have received a "/guiding/start" request
    And the test webhook receiver should not have received a "guide_started" event
    When the MCP client calls "start_guiding" with the JSON {"lease_id": "lease-g"}
    Then the tool result at "/state" should be the JSON "guiding"
    When the MCP client calls "stop_guiding" with the JSON {}
    Then the tool call should succeed

  Scenario: A lease id is never granted twice
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    And the MCP client holds train lease "lease-a" on train "main"
    When the MCP client calls "release_train_lease" with lease id "lease-a"
    And the MCP client calls "acquire_train_lease" for train "main" with lease id "lease-a"
    Then the tool call should return an error
    And the error message should contain "lease id 'lease-a' was used before"

  Scenario: A release that arrives before its acquire turns the acquire away
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    When the MCP client calls "release_train_lease" with lease id "lease-a"
    Then the tool result at "/released" should be the JSON false
    When the MCP client calls "acquire_train_lease" for train "main" with lease id "lease-a"
    Then the tool call should return an error
    And the error message should contain "lease id 'lease-a' was used before"

  Scenario: A call under a lease its holder released is refused, saying so
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    And the MCP client holds train lease "lease-a" on train "main"
    When the MCP client calls "release_train_lease" with lease id "lease-a"
    And the MCP client calls "move_focuser" with focuser "main-focuser" to position 25100 under lease "lease-a"
    Then the tool call should return an error
    And the error message should contain "lease 'lease-a' is not held: released by its holder"

  Scenario: An operator's release by the handle ends the lease, and its holder's next call is refused, naming the force release
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    And the MCP client holds train lease "lease-a" on train "main" for holder "night"
    When the MCP client releases lease "lease-a" by its handle
    Then the tool result at "/released" should be the JSON true
    When the MCP client calls "move_focuser" with focuser "main-focuser" to position 25100 under lease "lease-a"
    Then the tool call should return an error
    And the error message should contain "lease 'lease-a' is not held: released by an operator, by its handle"
    When the MCP client calls "list_train_leases" with the JSON {}
    Then the tool result at "/leases" should be the JSON []

  Scenario: A release that names both the id and a handle is refused
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    When the MCP client calls "release_train_lease" with the JSON {"lease_id": "lease-a", "handle": "lease-0000abcd"}
    Then the tool call should return an error
    And the error message should contain "exactly one"

  Scenario: The listing names every live lease by its handle, never by its id
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    And the MCP client holds train lease "lease-a" on train "main" for holder "night"
    When the MCP client calls "list_train_leases" with the JSON {}
    Then the listing should hold lease "lease-a" alone, by its handle
    And the tool result at "/leases/0/trains" should be the JSON ["main"]
    And the tool result at "/leases/0/holder" should be the JSON "night"
    And the tool result at "/leases/0/mount" should be the JSON false
    And the tool result at "/leases/0/in_flight" should be the JSON false
    And the tool result at "/leases/0/last_call_at" should be the JSON null
    And the listing's first lease should carry an RFC 3339 granted_at
    And the tool result should not carry the lease id "lease-a"

  Scenario: A renewal answers the idle window, and the renewal of a released lease is refused, saying why
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    And the MCP client holds train lease "lease-a" on train "main" with idle window "5m"
    When the MCP client calls "renew_train_lease" with the JSON {"lease_id": "lease-a"}
    Then the tool result at "/lease_id" should be the JSON "lease-a"
    And the tool result at "/idle" should be the JSON "5m"
    When the MCP client calls "release_train_lease" with lease id "lease-a"
    And the MCP client calls "renew_train_lease" with the JSON {"lease_id": "lease-a"}
    Then the tool call should return an error
    And the error message should contain "lease 'lease-a' is not held: released by its holder"

  Scenario: A lease with no call under it ends after its idle window, and a call under it is then refused, saying so
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    And the MCP client holds train lease "lease-a" on train "main" with idle window "1s"
    When 3 seconds pass with no call under the lease
    And the MCP client calls "move_focuser" with focuser "main-focuser" to position 25100 under lease "lease-a"
    Then the tool call should return an error
    And the error message should contain "lease 'lease-a' is not held: ended idle after 1s with no call under it"
    When the MCP client calls "move_focuser" with focuser "main-focuser" to position 25100
    Then the tool call should succeed

  Scenario: A capture under the lease through a camera outside it is refused, naming the camera and the lease's handle
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator and an offline camera "side-cam" in no train
    And the MCP client holds train lease "lease-a" on train "main"
    When the MCP client calls "capture" with camera "side-cam" for 200 ms under lease "lease-a"
    Then the tool call should return an error
    And the error message should contain "capture: camera 'side-cam' is not in lease"
    And the error message should name lease "lease-a" by its handle and holder "unnamed"
    And the error message should not carry the lease id "lease-a"

  Scenario: A train without a focuser takes a lease on what it has
    Given rp is running with a camera-only imaging train "solo" on the simulator
    When the MCP client calls "acquire_train_lease" with the JSON {"lease_id": "lease-a", "train_ids": ["solo"]}
    Then the tool result at "/devices" should be the JSON ["main-cam"]

  Scenario Outline: An acquire with <problem> is refused
    Given rp is running with imaging train "main" of a focuser, a filter wheel and a camera on the simulator
    When the MCP client calls "acquire_train_lease" with the JSON <arguments>
    Then the tool call should return an error
    And the error message should contain "<message>"

    Examples:
      | problem                          | arguments                                                         | message                                       |
      | an idle window over an hour      | {"lease_id": "lease-a", "train_ids": ["main"], "idle": "61m"}     | idle must be more than 0 s and at most 1h     |
      | no train                         | {"lease_id": "lease-a", "train_ids": []}                          | train_ids names no train                      |
      | a train rp does not know         | {"lease_id": "lease-a", "train_ids": ["nope"]}                    | train not found: nope                         |
      | an id with a space               | {"lease_id": "lease a", "train_ids": ["main"]}                    | lease_id must be 1 to 128 printable ASCII     |

  Scenario: An auto_focus sweep over a leased light path is refused at once, naming the lease
    Given a running Alpaca simulator
    And a stub guider in state "idle"
    And the stub guider's camera is the simulator's camera
    And rp is running with guiding train "guide" of a focuser and a camera on the simulator
    And the MCP client holds train lease "lease-a" on train "guide" for holder "night"
    When the MCP client calls auto_focus with train "guide", step_size 100 and half_width 200
    Then the tool call should return an error
    And the error message should name lease "lease-a" by its handle and holder "night"

  Scenario: start_cooldown without the lease is refused while a lease holds a camera with a ladder, and runs under it
    Given rp is running with imaging train "main" of a camera with cooler targets "-10, -5, 0" on the simulator
    And the MCP client holds train lease "lease-a" on train "main" for holder "night"
    When the MCP client calls "start_cooldown" with the JSON {}
    Then the tool call should return an error
    And the error message should contain "start_cooldown: camera 'main-cam' in train 'main' is held by lease"
    And the error message should name lease "lease-a" by its handle and holder "night"
    When the MCP client calls "start_cooldown" with the JSON {"lease_id": "lease-a"}
    Then the tool result at "/cameras" should be the JSON ["main-cam"]
    When the MCP client calls "start_warmup" with the JSON {}
    Then the tool call should succeed

  Scenario: A rotation that would bring guiding back is refused before anything is paused while another lease claims the mount
    Given a running Alpaca simulator
    And a stub guider in state "idle"
    And the stub guider's camera is the simulator's camera
    And rp is running with guiding train "guide" of a rotator and a camera on the simulator and imaging train "side" of an offline camera
    And the MCP client holds train lease "lease-s" on train "side" claiming the mount for holder "polar-align"
    When another client starts the stub guider guiding
    And the MCP client calls "move_rotator" with the JSON {"rotator_id": "main-rotator", "angle": 10.0}
    Then the tool call should return an error
    And the error message should contain "move_rotator: the mount is held by lease"
    And the error message should name lease "lease-s" by its handle and holder "polar-align"
    And the stub guider should not have received a "/guiding/pause" request
