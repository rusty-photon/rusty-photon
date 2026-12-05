"""Drive qhy-camera's wheel across a DC3 cut, over Alpaca, and print each step.

wheel_cut.py <slot> <cut_s> <after_s>

Connects the camera and the wheel, moves the wheel to <slot> and waits for it,
cuts DC3 (the QHY178M's cooler and wheel) for <cut_s> s through the Gemini
driver, restores it, then writes <slot> at once (the wheel homing), and again
<after_s> s after the restore (the wheel homed). After each write it polls
Position. Last, it disconnects and reconnects the wheel, whose connect reads
the slot the wheel reports at rest: where the wheel really is.
"""
import json
import sys
import time
import urllib.parse
import urllib.request

CAM = "http://127.0.0.1:11121/api/v1"
SW = "http://127.0.0.1:11132/api/v1/switch/0"
T0 = time.monotonic()
TX = 0


def call(method, url, **params):
    global TX
    TX += 1
    params.update(ClientID=7, ClientTransactionID=TX)
    data = urllib.parse.urlencode(params)
    start = time.monotonic()
    if method == "GET":
        req = urllib.request.Request(f"{url}?{data}")
    else:
        req = urllib.request.Request(url, data=data.encode(), method="PUT")
    with urllib.request.urlopen(req, timeout=120) as r:
        body = json.loads(r.read())
    return body, time.monotonic() - start


def log(event, **fields):
    print(json.dumps({"t": round(time.monotonic() - T0, 2), "utc": time.strftime("%H:%M:%S", time.gmtime()), "ev": event, **fields}), flush=True)


def wheel(method, member, **params):
    body, took = call(method, f"{CAM}/filterwheel/0/{member}", **params)
    return body, took


def position():
    body, took = wheel("GET", "position")
    return body.get("Value"), body["ErrorNumber"], body["ErrorMessage"], took


def write(slot, tag):
    body, took = wheel("PUT", "position", Position=slot)
    log("write", tag=tag, slot=slot, error=body["ErrorNumber"], message=body["ErrorMessage"], took=round(took, 3))
    return body["ErrorNumber"]


def poll(tag, secs, until=None):
    """Poll Position for up to `secs`; log each change; stop once it names `until`."""
    end = time.monotonic() + secs
    last = None
    while time.monotonic() < end:
        value, err, msg, took = position()
        now = (value, err, msg)
        if now != last:
            log("position", tag=tag, value=value, error=err, message=msg, took=round(took, 3))
            last = now
        if until is not None and value == until and err == 0:
            return True
        time.sleep(0.5)
    return False


def dc3(state):
    body, _ = call("PUT", f"{SW}/setswitch", Id=2, State=str(state).lower())
    log("dc3", state=state, error=body["ErrorNumber"])


def main():
    slot, cut, after = int(sys.argv[1]), float(sys.argv[2]), float(sys.argv[3])
    for dev in ("camera", "filterwheel"):
        body, took = call("PUT", f"{CAM}/{dev}/0/connected", Connected="true")
        log("connect", device=dev, error=body["ErrorNumber"], message=body["ErrorMessage"], took=round(took, 2))
        assert body["ErrorNumber"] == 0, f"precondition: {dev} connects"
    value, err, msg, _ = position()
    log("position", tag="connected", value=value, error=err, message=msg)
    assert err == 0, "precondition: the wheel reads a slot"
    if value != slot:
        assert write(slot, "settle") == 0, "precondition: the settle write goes out"
        assert poll("settle", 30, until=slot), f"precondition: the wheel reaches slot {slot}"
    time.sleep(2)
    write(slot, "rested")
    poll("rested", 1)
    time.sleep(1)
    dc3(False)
    time.sleep(cut / 2)
    write(slot, "unpowered")
    poll("unpowered", 2)
    time.sleep(max(0.0, cut / 2 - 2.5))
    dc3(True)
    restored = time.monotonic()
    time.sleep(1)
    write(slot, "homing")
    poll("homing", 5)
    time.sleep(max(0.0, after - (time.monotonic() - restored)))
    write(slot, "homed")
    poll("homed", 30, until=slot)
    for state in ("false", "true"):
        body, took = call("PUT", f"{CAM}/filterwheel/0/connected", Connected=state)
        log("reconnect", connected=state, error=body["ErrorNumber"], message=body["ErrorMessage"], took=round(took, 2))
    value, err, msg, _ = position()
    log("position", tag="reconnected", value=value, error=err, message=msg)
    for dev in ("filterwheel", "camera"):
        call("PUT", f"{CAM}/{dev}/0/connected", Connected="false")


if __name__ == "__main__":
    main()
