Feature: Power switching
  A workflow switches a power box's outputs through rp, and takes every
  device on an output out of rp's hands before it cuts the output. rp's
  power map, the outputs list of a switches entry, names each output by
  the name its driver reports, lists the roster ids of the devices the
  output feeds, and marks an output protected with the reason it is.

  disconnect_device holds a device out of the reconnect supervisor and
  sends its driver Connected=false; the supervisor then leaves it alone.
  connect_device releases the hold-out and connects the device at once,
  and leaves a live session as it is rather than cycling it.

  get_switch reads an output beside the devices the power map puts on
  it. set_switch refuses an output the map does not list, refuses to
  switch off a protected output, and refuses to switch off an output
  while a device on it is not held out.

  restart_service has the driver service that serves a device restart,
  once every device rp has on the service is held out, and waits for the
  service's next process to answer. A service that takes no restart
  requests is reported, not waited on.

  An output marked daily is one the night switches. power_down holds out
  every device the map puts on its outputs and cuts them; power_up
  switches its outputs on, waits settle once something went on, restarts
  once each service with a device on them, and connects every device on
  those services. Both take every daily output when the call names none,
  and nothing for an empty list. power_down refuses the whole call for a
  protected output, and both refuse one the map does not list.
  get_power_map reads every mapped output of every power box.

  A camera that get_switch, get_power_map and power_up list carries its
  roster entry's wedge_check, true unless the entry sets it false: false
  marks a camera the night's camera check passes over. rp reports the
  flag and acts on it nowhere itself.

  Each of those tools but the two reads counts as actuating on every
  device it reaches, and is refused at once, before anything is
  switched, held out or restarted, where a train lease other than the
  one it carries holds one of them, naming that lease's handle and
  holder. A device no lease holds is free to them.

  Background:
    Given a stub power box with the outputs "Camera Power", "Dew Heater", "Host Power" and "Spare Output", all on
    And a stub Alpaca service hosting a camera
    And rp is configured with a camera on the stub service
    And the stub camera is the camera of imaging train "main"
    And rp's power map puts "main-cam" on the stub power box's "Camera Power" output
    And rp's power map marks the stub power box's "Camera Power" output daily
    And rp's power map lists the stub power box's "Dew Heater" output with no devices
    And rp's power map protects the stub power box's "Host Power" output because "the host runs off it"
    And an equipment reconnect interval of 300 milliseconds
    And a test webhook receiver subscribed to "equipment_changed"
    When rp starts

  Scenario: An output reads back with the devices the power map puts on it
    When the MCP client calls "get_switch" with the JSON {"switch_id": "power-box", "output": "Camera Power"}
    Then the tool result at "/outputs/0/name" should be the JSON "Camera Power"
    And the tool result at "/outputs/0/index" should be the JSON 0
    And the tool result at "/outputs/0/on" should be the JSON true
    And the tool result at "/outputs/0/mapped" should be the JSON true
    And the tool result at "/outputs/0/protected" should be the JSON null
    And the tool result at "/outputs/0/devices" should be the JSON [{"device_id": "main-cam", "kind": "camera", "connected": true, "held_out": false, "wedge_check": true}]

  Scenario: Every output the box reports reads back, an unmapped one included
    When the MCP client calls "get_switch" with the JSON {"switch_id": "power-box"}
    Then the tool result at "/outputs/2/name" should be the JSON "Host Power"
    And the tool result at "/outputs/2/protected" should be the JSON "the host runs off it"
    And the tool result at "/outputs/3/name" should be the JSON "Spare Output"
    And the tool result at "/outputs/3/mapped" should be the JSON false
    And the tool result at "/unmatched" should be the JSON []

  Scenario: An output stays on while a device on it is still connected through rp
    When the MCP client calls "set_switch" with the JSON {"switch_id": "power-box", "output": "Camera Power", "on": false}
    Then the tool call should return an error
    And the error message should contain "main-cam"
    And the stub power box's "Camera Power" output should be on

  Scenario: An output switches off once every device on it is held out
    When the MCP client calls "disconnect_device" with the JSON {"device_id": "main-cam"}
    Then the tool result at "/close" should be the JSON "closed"
    And the tool result at "/kind" should be the JSON "camera"
    And the stub camera should read disconnected
    And an "equipment_changed" event should report the device "main-cam" as disconnected
    And the equipment status should show the camera "main-cam" held out
    When the MCP client calls "set_switch" with the JSON {"switch_id": "power-box", "output": "Camera Power", "on": false}
    Then the tool result at "/on" should be the JSON false
    And the stub power box's "Camera Power" output should be off

  Scenario: The reconnect supervisor leaves a held-out device disconnected
    When the MCP client calls "disconnect_device" with the JSON {"device_id": "main-cam"}
    And the reconnect supervisor has passed the stub power box 3 more times
    Then the stub camera should read disconnected
    And the equipment status should show the camera "main-cam" held out

  Scenario: connect_device gives a held-out device back to rp at once
    When the MCP client calls "disconnect_device" with the JSON {"device_id": "main-cam"}
    And the MCP client calls "connect_device" with the JSON {"device_id": "main-cam"}
    Then the tool result at "/connected" should be the JSON true
    And the stub camera should read connected
    And an "equipment_changed" event should report the device "main-cam" as connected
    And the equipment status should show the camera "main-cam" connected and not held out

  Scenario: connect_device leaves a live session as it is
    When the MCP client calls "connect_device" with the JSON {"device_id": "main-cam"}
    Then the tool result at "/connected" should be the JSON true
    And the stub camera should have been sent Connected=true once and Connected=false never

  Scenario: A protected output is never switched off
    When the MCP client calls "set_switch" with the JSON {"switch_id": "power-box", "output": "Host Power", "on": false}
    Then the tool call should return an error
    And the error message should contain "the host runs off it"
    And the stub power box's "Host Power" output should be on

  Scenario: An output the power map does not list is not switched
    When the MCP client calls "set_switch" with the JSON {"switch_id": "power-box", "output": "Spare Output", "on": false}
    Then the tool call should return an error
    And the error message should contain "power map"
    And the stub power box's "Spare Output" output should be on

  Scenario: An output that feeds no device switches off and back on
    When the MCP client calls "set_switch" with the JSON {"switch_id": "power-box", "output": "Dew Heater", "on": false}
    Then the tool result at "/on" should be the JSON false
    And the stub power box's "Dew Heater" output should be off
    When the MCP client calls "set_switch" with the JSON {"switch_id": "power-box", "output": "Dew Heater", "on": true}
    Then the tool result at "/on" should be the JSON true
    And the stub power box's "Dew Heater" output should be on

  Scenario: A device id rp does not know is refused
    When the MCP client calls "disconnect_device" with the JSON {"device_id": "no-such-device"}
    Then the tool call should return an error
    And the error message should contain "no-such-device"

  Scenario: A service restarts only once every device rp has on it is held out
    When the MCP client calls "restart_service" with the JSON {"device_id": "main-cam"}
    Then the tool call should return an error
    And the error message should contain "main-cam"
    And the stub camera's service should have been asked to restart 0 times

  Scenario: A held-out device's service restarts and rp waits for its next process
    When the MCP client calls "disconnect_device" with the JSON {"device_id": "main-cam"}
    And the MCP client calls "restart_service" with the JSON {"device_id": "main-cam"}
    Then the tool result at "/restart" should be the JSON "restarted"
    And the tool result at "/devices" should be the JSON ["main-cam"]
    And the tool result at "/service" should be the stub camera's service address
    And the stub camera's service should have been asked to restart 1 time
    When the MCP client calls "connect_device" with the JSON {"device_id": "main-cam"}
    Then the tool result at "/connected" should be the JSON true
    And the stub camera should read connected

  Scenario: A service that takes no restart requests is reported
    When the MCP client calls "disconnect_device" with the JSON {"device_id": "power-box"}
    And the MCP client calls "restart_service" with the JSON {"device_id": "power-box"}
    Then the tool call should return an error
    And the error message should contain "takes no restart requests"

  Scenario: An output reads back with its daily mark
    When the MCP client calls "get_switch" with the JSON {"switch_id": "power-box", "output": "Camera Power"}
    Then the tool result at "/outputs/0/daily" should be the JSON true
    When the MCP client calls "get_switch" with the JSON {"switch_id": "power-box", "output": "Dew Heater"}
    Then the tool result at "/outputs/0/daily" should be the JSON false

  Scenario: The power map reads whole, every mapped output with its devices
    When the MCP client calls "get_power_map" with the JSON {}
    Then the tool result at "/outputs" should be the JSON [{"switch_id": "power-box", "output": "Camera Power", "daily": true, "protected": null, "on": true, "devices": [{"device_id": "main-cam", "kind": "camera", "connected": true, "held_out": false, "wedge_check": true}]}, {"switch_id": "power-box", "output": "Dew Heater", "daily": false, "protected": null, "on": true, "devices": []}, {"switch_id": "power-box", "output": "Host Power", "daily": false, "protected": "the host runs off it", "on": true, "devices": []}]

  Scenario: power_down holds out every device on the daily outputs and cuts them
    When the MCP client calls "power_down" with the JSON {}
    Then the tool result at "/outputs" should be the JSON [{"switch_id": "power-box", "output": "Camera Power", "on": false}]
    And the tool result at "/devices" should be the JSON [{"device_id": "main-cam", "kind": "camera", "close": "closed"}]
    And the stub power box's "Camera Power" output should be off
    And the stub power box's "Dew Heater" output should be on
    And the stub camera should read disconnected
    And the equipment status should show the camera "main-cam" held out

  Scenario: power_down refuses a protected output and switches nothing
    When the MCP client calls "power_down" with the JSON {"outputs": [{"switch_id": "power-box", "output": "Camera Power"}, {"switch_id": "power-box", "output": "Host Power"}]}
    Then the tool call should return an error
    And the error message should contain "the host runs off it"
    And the stub power box's "Camera Power" output should be on
    And the stub camera should read connected

  Scenario: An empty list of outputs switches nothing
    When the MCP client calls "power_down" with the JSON {"outputs": []}
    Then the tool result at "/outputs" should be the JSON []
    And the tool result at "/devices" should be the JSON []
    And the stub power box's "Camera Power" output should be on
    And the stub camera should read connected

  Scenario: power_up switches an output back on, restarts its device's service once and connects the device
    When the MCP client calls "power_down" with the JSON {}
    And the MCP client calls "power_up" with the JSON {"settle": "100ms"}
    Then the tool result at "/outputs" should be the JSON [{"switch_id": "power-box", "output": "Camera Power", "on": true, "switched": true}]
    And the tool result at "/services/0/devices" should be the JSON ["main-cam"]
    And the tool result at "/services/0/restart" should be the JSON "restarted"
    And the tool result at "/devices" should be the JSON [{"device_id": "main-cam", "kind": "camera", "connected": true, "wedge_check": true}]
    And the stub power box's "Camera Power" output should be on
    And the stub camera's service should have been asked to restart 1 time
    And the stub camera should read connected
    And the equipment status should show the camera "main-cam" connected and not held out

  Scenario: power_up restarts the service of a device whose output was already on
    When the MCP client calls "power_up" with the JSON {"settle": "100ms"}
    Then the tool result at "/outputs/0/switched" should be the JSON false
    And the tool result at "/services/0/restart" should be the JSON "restarted"
    And the tool result at "/devices/0/connected" should be the JSON true
    And the stub camera's service should have been asked to restart 1 time

  Scenario: A camera whose roster entry sets wedge_check false reads so on power_up and on the power map
    Given the roster entry of "main-cam" sets wedge_check false
    When rp is restarted
    And the MCP client calls "power_up" with the JSON {"settle": "100ms"}
    Then the tool result at "/devices" should be the JSON [{"device_id": "main-cam", "kind": "camera", "connected": true, "wedge_check": false}]
    When the MCP client calls "get_power_map" with the JSON {}
    Then the tool result at "/outputs/0/devices" should be the JSON [{"device_id": "main-cam", "kind": "camera", "connected": true, "held_out": false, "wedge_check": false}]
    When the MCP client calls "get_switch" with the JSON {"switch_id": "power-box", "output": "Camera Power"}
    Then the tool result at "/outputs/0/devices/0/wedge_check" should be the JSON false

  Scenario: power_up refuses an output the power map does not list
    When the MCP client calls "power_up" with the JSON {"outputs": [{"switch_id": "power-box", "output": "Spare Output"}]}
    Then the tool call should return an error
    And the error message should contain "power map"
    And the stub camera's service should have been asked to restart 0 times

  Scenario: power_up refuses a settle longer than five minutes
    When the MCP client calls "power_up" with the JSON {"settle": "6m"}
    Then the tool call should return an error
    And the error message should contain "longer than"

  Scenario Outline: A <tool> that reaches a device a lease holds is refused without the lease, naming it, and touches nothing
    Given the MCP client holds train lease "lease-a" on train "main" for holder "night"
    When the MCP client calls "<tool>" with the JSON <arguments>
    Then the tool call should return an error
    And the error message should contain "<tool>: camera 'main-cam' in train 'main' is held by lease"
    And the error message should name lease "lease-a" by its handle and holder "night"
    And the stub power box's "Camera Power" output should be on
    And the stub camera should read connected
    And the stub camera's service should have been asked to restart 0 times

    Examples:
      | tool              | arguments                                                         |
      | disconnect_device | {"device_id": "main-cam"}                                         |
      | connect_device    | {"device_id": "main-cam"}                                         |
      | restart_service   | {"device_id": "main-cam"}                                         |
      | set_switch        | {"switch_id": "power-box", "output": "Camera Power", "on": true}  |
      | power_down        | {}                                                                |
      | power_up          | {"settle": "100ms"}                                               |

  Scenario: The calls that reach a device a lease holds run under that lease
    Given the MCP client holds train lease "lease-a" on train "main" for holder "night"
    When the MCP client calls "disconnect_device" with the JSON {"device_id": "main-cam", "lease_id": "lease-a"}
    Then the tool result at "/close" should be the JSON "closed"
    When the MCP client calls "set_switch" with the JSON {"switch_id": "power-box", "output": "Camera Power", "on": false, "lease_id": "lease-a"}
    Then the tool result at "/on" should be the JSON false
    And the stub power box's "Camera Power" output should be off
    When the MCP client calls "power_up" with the JSON {"settle": "100ms", "lease_id": "lease-a"}
    Then the tool result at "/devices/0/connected" should be the JSON true
    And the stub power box's "Camera Power" output should be on
    And the stub camera's service should have been asked to restart 1 time
