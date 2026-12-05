"""Run cfw_probe's `rested` mode in the win11 guest across a DC3 cut switched from the host.

win_rested.py <out.jsonl> <slot> <cut_s> [<via>]

Starts the probe in the guest in the background (output to a file there), waits
for its `ready`, cuts DC3 10 s later for <cut_s> s through the host's Gemini
driver, restores it, waits for the probe's `done`, and copies the output here.
"""
import json
import subprocess
import sys
import time
import urllib.parse
import urllib.request

HERE = "/tmp/claude-1000/hw2012/win"
GUEST_DIR = r"C:\rp\fw9\target\debug\examples"
SW = "http://127.0.0.1:11132/api/v1/switch/0"


def winexec(script, timeout=120):
    r = subprocess.run(["python3", f"{HERE}/winexec.py", "--timeout", str(timeout), "-c", script],
                       capture_output=True, text=True)
    return r.stdout


def dc3(state):
    data = urllib.parse.urlencode({"Id": 2, "State": str(state).lower(), "ClientID": 1, "ClientTransactionID": 1}).encode()
    with urllib.request.urlopen(urllib.request.Request(f"{SW}/setswitch", data=data, method="PUT"), timeout=30) as r:
        body = json.loads(r.read())
    print(f"dc3 {state} at {time.strftime('%H:%M:%S', time.gmtime())} UTC error={body['ErrorNumber']}", flush=True)


def main():
    out, slot, cut = sys.argv[1], int(sys.argv[2]), float(sys.argv[3])
    via = sys.argv[4] if len(sys.argv) > 4 else ""
    secs = int(10 + cut + 60)
    name = out.rsplit("/", 1)[-1]
    guest_out = rf"C:\rp\fw9\{name}"
    winexec(f"""
Set-Content -Path C:\\rp\\fw9\\run_probe.cmd -Value 'cd /d {GUEST_DIR} && cfw_probe.exe rested {slot} {secs} {via} > {guest_out} 2>&1'
Remove-Item {guest_out} -ErrorAction SilentlyContinue
$r = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{{CommandLine='cmd /c C:\\rp\\fw9\\run_probe.cmd'}}
"started pid $($r.ProcessId) rc $($r.ReturnValue)"
""")
    deadline = time.time() + 120
    while time.time() < deadline:
        if "READY" in winexec(f"if (Select-String -Path {guest_out} -Pattern '\"ev\":\"ready\"' -Quiet -ErrorAction SilentlyContinue) {{ 'READY' }}", 30):
            break
        time.sleep(1)
    else:
        print("probe never got ready")
        print(winexec(f"Get-Content {guest_out} -Tail 20"))
        sys.exit(1)
    print(f"ready seen at {time.strftime('%H:%M:%S', time.gmtime())} UTC", flush=True)
    time.sleep(10)
    dc3(False)
    time.sleep(cut)
    dc3(True)
    deadline = time.time() + secs + 60
    while time.time() < deadline:
        if "DONE" in winexec(f"if (Select-String -Path {guest_out} -Pattern '\"ev\":\"done\"' -Quiet -ErrorAction SilentlyContinue) {{ 'DONE' }}", 30):
            break
        time.sleep(3)
    else:
        print("probe never finished")
    text = winexec(f"Get-Content {guest_out} -Raw", 60)
    with open(out, "w") as f:
        f.write(text)
    print(f"saved {out}: {len(text.splitlines())} lines")


if __name__ == "__main__":
    main()
