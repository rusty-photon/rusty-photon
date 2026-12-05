# qhy-camera on Linux: QHY178M + CFW, 2026-12-05 (a wheel whose 12 V is cut)

This is a recorded Linux run against the dev box's QHY178M + CFW3. It covers one
rule of the service's
[filter wheel contract](../../services/qhy-camera.md#filterwheel-when-a-cfw-is-detected):
- **FW9:** a write of the slot a settled wheel was left on reads the wheel first. A
  status naming another slot holds the wheel on no slot, `Position` reports that
  until a write goes out, and the write goes through the slot the status names.

The QHY178M stays on USB when its 12 V is cut. That 12 V, the Gemini Advanced 3's
DC3, feeds the camera's cooler and its wheel, so a cut leaves the camera's session
running while the wheel loses its power and homes to slot 0 when the power returns.
The record holds three things:

- what the wheel's queries answer through such a cut, measured with `cfw_probe`;
- the service on `main` and with the fix, driven through the same cut over Alpaca;
- the wheel's ConformU suites on the fix.

As in the earlier QHY records, nothing here is optical. The wheel is not in the
camera's light path, so all of it is what the CFW reports, how long each query
takes, and where a fresh connect finds the wheel.

## What was tested

| | |
|---|---|
| Commit | [`b2880f8a`](https://github.com/rusty-photon/rusty-photon/commit/b2880f8a) (branch `fix/qhy-wheel-homed-under-cache`), on `main` at `975505f8` |
| Before | [`975505f8`](https://github.com/rusty-photon/rusty-photon/commit/975505f8) (`main`), run the same way, under *The service on `main`* |
| Service | `qhy-camera`, **real-SDK** build (default features), `cargo run -p qhy-camera -- --config <config> -l debug` (dev profile), config `{"server": {"port": 11121, "bind_address": "127.0.0.1"}}`; rustc 1.100.1 (20ddd0171 2026-11-25) |
| Power | `gemini-powerbox-adv3-driver`, `cargo run` from the same tree on `127.0.0.1:11132`; DC3 is its switch 2 |
| Probe | `qhyccd-rs`'s [`cfw_probe`](../../../crates/qhyccd-rs/examples/cfw_probe.rs), mode `rested` as at `b2880f8a`, `cargo build -p qhyccd-rs --example cfw_probe`, run with the service stopped. The first run predates the mode's optional `<via>`, the mode otherwise the same |
| Script | [`wheel_cut.py`](wheel_cut.py), as run, against the two services' Alpaca APIs |
| SDK | QHYCCD SDK **26.06.04** (the SDK logs `26.6.4.16 svn: 17228`), linked statically from `libqhyccd.a`, sha256 `da1d3836d4eaacad171108d9ec48136cbd932f4b06a5634da60c47fd70f969e3` |
| Platform | Fedora Linux 44 (Workstation Edition) x86_64, kernel 7.2.11-200.fc44 |
| Camera | QHY178M-Cool, SDK id `QHY178M-222b16468c5966524`, with its 7-slot CFW3; USB A of the Gemini Advanced 3 feeds the camera, DC3 its cooler and its wheel |
| ConformU | **4.5.3** build 56334.33d9e18 (the latest release), against `http://127.0.0.1:11121/api/v1/filterwheel/0` |

DC3 was off when the run began, the owner's setting between sessions. It was
switched on at 06:36:18 UTC and was on for 7 minutes before the first service start.
Both service starts enumerated both devices (`cameras=1 filter_wheels=1`). DC3 was
switched off again at 07:00:05 UTC, after the run. Times below are UTC.

## Verdicts

| Device | Suite | Result |
|---|---|---|
| FilterWheel | `alpacaprotocol` | no errors, issues or information alerts ([log](alpacaprotocol-filterwheel.log)) |
| FilterWheel | `conformance` | *"no errors, warnings or issues found"*; every member within its target response time ([log](conformance-filterwheel.log), [results](conformance-filterwheel-results.json)) |

`ErrorCount` / `IssueCount` / `ConfigurationAlertCount` / `TimingIssuesCount` are all
**0**. ConformU's second move to slot 6, with the wheel already on slot 6, is the
write FW9 reads first: it was written in 0.256 s. Its first move, on a fresh
connection, went through FW7's prime and was written in 0.773 s, and its other moves
in 0.021 s. The camera's suites were not run: the change does not reach the camera.

## What the wheel answers through a cut

`cfw_probe rested 4 80` (06:37 UTC) and `cfw_probe rested 4 80 2` (06:40 UTC) open the
camera, run the handshake's init, and bring the wheel to slot 4: from slot 0 in the
first run, and through slot 2 in the second. Each prints `ready` and then, every
0.25 s, asks the plug query, `CfwPort`'s availability, the status and the slot count,
timing each. 10 s after `ready` DC3 was cut for 10 s. The files keep the probe's
JSON lines and leave out the SDK's own log lines between them, which carry a local
path: [first run](probe-rested-slot4.jsonl), [second run](probe-rested-slot4-via2.jsonl).

| | At rest, powered (31 reads a run) | Cut and homing (48 reads a run, ≈27 s) |
|---|---|---|
| Status | slot 4, then slot 0 after the homing; ≈255 ms | the slot commanded before the last move, slot 0 in the first run and slot 2 in the second; ≈100 ms |
| Plug query | `true`, ≈503 ms, except once in the first run: `false`, 471 ms | `false`, ≈100 ms |
| Slot count | 7, ≈758 ms | fails, ≈100 ms |
| `CfwPort` available | yes, < 0.1 ms | yes, < 0.1 ms |

The stretch in the right-hand column began with the cut and ended about 17 s after
the power returned, with the wheel resting on slot 0. The status, the plug query and
the slot count each tell that stretch apart, but none in less than ≈255 ms at rest, so
only a write asks (FW9). In transit the Linux SDK's status names the slot commanded
before the move under way (FW7), and through a cut it names the same.

## The service on `main`

[`service-main-slot3.jsonl`](service-main-slot3.jsonl), 06:45 UTC, `975505f8`. The
script connects the camera and the wheel, moves the wheel to slot 3 and waits for
it, cuts DC3 for 10 s, writes slot 3 1 s after the power returns and again 30 s after
it, and then disconnects and reconnects the wheel, whose connect reads where it rests.

| Step | Result |
|---|---|
| Write of slot 3, 1 s after the power returned | `OK` in 0.001 s; `Position` 3 |
| Write of slot 3, 30 s after the power returned | `OK` in 0.001 s; `Position` 3 |
| Reconnect | `Position` **0** |

Nothing went to the wheel, and `Position` named slot 3 while the wheel rested on
slot 0.

## The service with the fix

[`service-fix-slot3.jsonl`](service-fix-slot3.jsonl) at 06:55 UTC and
[`service-fix-slot5.jsonl`](service-fix-slot5.jsonl) at 06:57 UTC, `b2880f8a`. The same
sequence, with one more write of the slot 5 s into the cut, which made the cut last
10.8 s. The second run left the wheel on slot 5, reached from slot 3, the first run's
slot.

| Step | Slot 3 | Slot 5 |
|---|---|---|
| Write, 5 s into the cut | `INVALID_OPERATION` in 1.175 s: *the filter wheel is not on slot 3, where it was left; its status names slot 0; the wheel's status did not name slot 0, the one it stands on* | `INVALID_OPERATION` in 1.174 s: the same, its status naming slot 3 |
| `Position` after it | error `0x500`: *the filter wheel is not on slot 3, where it was left; its status names slot 0* | the same for slot 5, naming slot 3 |
| Write, 1 s after the power returned | `INVALID_OPERATION` in 1.174 s: *the wheel's status did not name slot 3, the one it stands on* | the same for slot 5 |
| Write, 30 s after the power returned | `OK` in 1.279 s | `OK` in 1.279 s |
| `Position` after it | −1, then 3 four seconds later | −1, then 5 |
| Reconnect | `Position` **3** | `Position` **5** |

The service logged the wheel found off its slot once a run, at the write in the cut.
The write after the power returned found the failure already reported, read the
status afresh and went through the slot it named, as a write after a failed move does
(FW8). The homing dropped that prime, so the write was refused. In each run the
write 30 s after the power returned read slot 0, primed through it, and sent the
slot.

Five more writes of the slot the wheel rested on, after the ConformU run, each took
256 ms, the one status read, and sent nothing.
