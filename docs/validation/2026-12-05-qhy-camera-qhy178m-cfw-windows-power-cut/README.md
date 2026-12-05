# qhy-camera on Windows: QHY178M + CFW, 2026-12-05 (a wheel whose 12 V is cut)

This is a recorded Windows run against the dev box's QHY178M + CFW3, passed through to
a Windows 11 KVM guest. It is the Windows half of the
[Linux record of the same day](../2026-12-05-qhy-camera-qhy178m-cfw-linux-power-cut/README.md)
and covers the same rule of the service's
[filter wheel contract](../../services/qhy-camera.md#filterwheel-when-a-cfw-is-detected):
- **FW9:** a write of the slot a settled wheel was left on reads the wheel first.

The QHY178M stays on USB when its 12 V is cut. That 12 V, the Gemini Advanced 3's
DC3, feeds its cooler and its wheel, so a cut leaves the camera's session running
while the wheel loses its power and homes to slot 0 when the power returns. The
record holds what the Windows SDK answers through such a cut, measured with
`cfw_probe`, the service driven through the same cut over Alpaca, and the wheel's
ConformU suites.

## What was tested

| | |
|---|---|
| Commit | [`c758df2a`](https://github.com/rusty-photon/rusty-photon/commit/c758df2a) (branch `fix/qhy-wheel-homed-under-cache`), built in the guest from a detached worktree |
| Service | `qhy-camera`, **real-SDK** build (default features), `cargo run -p qhy-camera -- --config <config> -l debug` (dev profile) in the guest, config `{"server": {"port": 11121, "bind_address": "127.0.0.1"}}`, driven from the host through an SSH port forward; rustc 1.100.1 (20ddd0171 2026-11-25) |
| Power | `gemini-powerbox-adv3-driver` on the host, `cargo run` from the same commit's tree on `127.0.0.1:11132`; DC3 is its switch 2 |
| Probe | `qhyccd-rs`'s [`cfw_probe`](../../../crates/qhyccd-rs/examples/cfw_probe.rs), mode `rested` as at `c758df2a`, `cargo build -p qhyccd-rs --example cfw_probe` in the guest, run with the service stopped, by [`win_rested.py`](win_rested.py) on the host |
| Script | [`wheel_cut.py`](wheel_cut.py), as run, the Linux record's script |
| SDK | QHYCCD SDK **26.06.04**, the version the Windows package pins: `qhyccd.dll` file version 26.6.4.16, sha256 `c7cea0039c3719388dcbb38f02524d4bdc6aaa827495056a2ec3b5bb24551d5f`, beside each executable; the import library from the All-in-One SDK |
| Platform | Windows 11 Pro build 26200 x64, a KVM guest on the dev box (Fedora Linux 44 host), the camera passed through as a USB host device |
| Camera | QHY178M-Cool, SDK id `QHY178M-222b16468c5966524`, with its 7-slot CFW3; USB A of the Gemini Advanced 3 feeds the camera, DC3 its cooler and its wheel |
| ConformU | **4.5.3** build 56334.33d9e18 (the latest release, installed for this run from its installer, checked against GitHub's SHA-256), in the guest against `http://127.0.0.1:11121/api/v1/filterwheel/0` |

The guest's own `rusty-photon-qhy-camera`, `rusty-photon-rp` and
`rusty-photon-sentinel` services were stopped for the run, so none of them held the
camera, and started again after it. DC3 was switched on at 14:50:41 UTC, and USB A
was cut for 5 s and restored, so the camera was attached to the guest freshly powered:
a QHY handed from the host to the guest without a power cycle wedges. The service start
enumerated both devices (`cameras=1 filter_wheels=1`). Afterwards the camera was
detached, power-cycled again for the host, and DC3 switched off at 15:05:53 UTC, the
owner's setting between sessions. Times below are UTC.

## Verdicts

| Device | Suite | Result |
|---|---|---|
| FilterWheel | `alpacaprotocol` | no errors, issues or information alerts ([log](alpacaprotocol-filterwheel.log)) |
| FilterWheel | `conformance` | *"no errors, warnings or issues found"*; every member within its target response time ([log](conformance-filterwheel.log), [results](conformance-filterwheel-results.json)) |

`ErrorCount` / `IssueCount` / `ConfigurationAlertCount` / `TimingIssuesCount` are all
**0**. ConformU makes two repeat moves, to slot 6 and later to slot 0, each with the
wheel already there: those are the writes FW9 reads first, and each was written in
0.257 s. Its other moves were written in 0.030–0.033 s, its first included: the
process had seen the wheel report itself moving, so it needed no prime (FW7). The camera's suites were not run: the change
does not reach the camera.

## What the wheel answers through a cut

`cfw_probe rested 4 80` (14:51), `cfw_probe rested 4 80 2` (14:54) and `cfw_probe
rested 0 80` (14:56) are the Linux record's three runs: the wheel brought to slot 4
from slot 0, brought to slot 4 through slot 2, and found on slot 0 with nothing
commanded in the process. 10 s after each printed `ready`, DC3 was cut for 10 s. The
files keep the probe's JSON lines: [first run](probe-rested-slot4.jsonl),
[second run](probe-rested-slot4-via2.jsonl), [third run](probe-rested-slot0-unmoved.jsonl).

| | At rest, powered (89 reads in all) | Cut and homing (149 reads in all, 26–31 s a run) |
|---|---|---|
| Status | the slot the wheel rests on; ≈255 ms | `N` (raw 78), a wheel moving, in every read of all three runs; ≈100–110 ms |
| Plug query | `true`, ≈503 ms | `false`, ≈100 ms |
| Slot count | 7, ≈758 ms | fails, ≈100 ms |

The stretch in the right-hand column began with the cut and ended 17–22 s after the
power returned, with the wheel resting on slot 0. Where Linux names the slot commanded
before the last move, Windows answers `N`, whatever was commanded before. The counts
leave out, as the Linux record's do, the reads that straddled the cut or the restore:
one plug query in the third run still answered `true` at the cut, and one slot count
in the second answered as the homing ended.

## The service through a cut

[`service-slot0-unmoved.jsonl`](service-slot0-unmoved.jsonl) at 14:58 UTC and
[`service-slot3.jsonl`](service-slot3.jsonl) at 14:59 UTC, one service process, the
first run its first wheel session. The script writes the slot before the cut, 5 s into
the cut, 1 s after the power returned and 30 s after, and then reconnects the wheel,
whose connect reads where it rests.

| Step | Slot 0, never moved | Slot 3, moved there by the connection |
|---|---|---|
| Write, before the cut | `OK` in 1.016 s: the status and the slot count, nothing sent | `OK` in 1.016 s: the status and the slot count, nothing sent |
| Write, 5 s into the cut | `OK` in 0.401 s: the status said `N`, so the wheel was not where it was left; slot 0 went out unprimed, and the wheel dropped it | `OK` in 0.393 s: the same, slot 3 |
| `Position` after it | −1, moving | −1, moving |
| Write, 1 s after the power returned | `OK` in 0.106 s: the move was still under way, nothing sent | `OK` in 0.109 s: the same |
| `Position` after it | −1 | −1 |
| Write, 30 s after the power returned | `OK` in 1.016 s: the homing had ended on slot 0, the move's slot, which `Position` named; the status and the slot count, nothing sent | `OK` in 0.532 s: the move had outlived its 30 s deadline with the status naming slot 0; slot 3 went out again |
| `Position` after it | 0 | −1, then 3 four seconds later |
| Reconnect | `Position` **0** | `Position` **3** |

The service logged the wheel found off its slot, its status naming no slot, at the
write in each cut, and the slot-3 move failed at its deadline (`the filter wheel did not
reach slot 3 within 30s; its status names slot 0`) at the write 30 s after the power
returned. No write was refused: under the Windows SDK the write goes out and `Position`
reads the moving sentinel while the wheel has no power and while it homes, so rp's
`set_filter` waits rather than takes a frame. The move then arrives, where the wheel
homed onto its slot, or fails at its deadline, and the next write sends the wheel back.

The slot-3 connection's first move went out unprimed, so it knew no slot sent before
the last, and its write before the cut read the slot count too: 1.016 s, against the
0.257 s of ConformU's repeat writes on a connection that had moved the wheel.

The run before the fix was not repeated here. On `main` a write of the slot already
commanded returns at once, with no SDK call, whatever the platform; the Linux record
holds that run.
