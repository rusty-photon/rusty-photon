# rig2's train lease by day: a second workflow and a dark build refused while it holds, 2026-12-06

Stage L7 of the train-leases plan
([the plan](../../plans/archive/train-leases.md#stages)) asks for a night under
leases on a rig, with a dark build refused while it runs. This record
is its daytime part: `rp`'s train lease on rig2, taken by a stand-in
for a night's lease, and other workflows refused while it holds, a dark
build among them.

**The lease holds on rig2, and every other workflow is refused naming
it, before anything moves.** A lease on both trains and the mount,
shaped as a night's lease
([session-runner.md § The night's lease](../../services/session-runner.md#the-nights-lease)),
was granted, listed and renewed. A second workflow's acquire on the
imaging train was refused, naming the lease's handle and holder. So
were `calibrator-flats`' `take_flats` and `guide-darks`'
`build_guide_darks`, each called with no `lease_id`, at the acquire
each takes before its first device call. Each release left `rp`
holding no lease.

This is the fourth kind of record [the index](../README.md) names: a
check a plan's stage asks for on a rig. Its evidence is the scripts as
run and their output, from which only PowerShell's progress records
(its `CLIXML` lines) are left out:

- the lease and the flats run: [l7-day-leases.ps1](l7-day-leases.ps1),
  [day-leases.txt](day-leases.txt);
- the dark build: [l7-day-darks.ps1](l7-day-darks.ps1),
  [day-darks.txt](day-darks.txt);
- both load [l7-mcp.ps1](l7-mcp.ps1);
- `guide-darks`' install on rig2 between the two:
  [l7-gd-install-a.ps1](l7-gd-install-a.ps1),
  [gd-install-a.txt](gd-install-a.txt),
  [l7-gd-install-b.ps1](l7-gd-install-b.ps1),
  [gd-install-b.txt](gd-install-b.txt).

No ConformU run was made: the check is of `rp`'s lease tools and two
tool providers, not of an Alpaca device.

## What was tested

| | |
|---|---|
| Rig | rig2: Windows 11 Pro x64 |
| `rp` and the providers | The nightly suite MSI `0.1.0+nightly.202612060447.g42b0863`, [`42b08630`](https://github.com/rusty-photon/rusty-photon/commit/42b08630) (`main`), installed on 2026-12-06. It carries stages L1 to L6. Its `GuideDarks` feature was added for this check (§ guide-darks on rig2) |
| Trains | rig2's `rp.json`: `main` (imaging) and `guide` (guiding). The lease's answer lists the devices they hold: `flat-panel`, `focuslynx`, `qhy5iii678m`, `qhy600m-cfw`, `qhy600m`, the two cameras among them. The guide camera sits behind the imaging train's cover, so `flat-panel` is the guiding train's cover calibrator too |
| The night | `session-runner`'s `night.json` in phase `day`, no lease held |
| Time | 2026-12-06 15:56:51 UTC (the lease and the flats run) and 16:07:38 UTC (the dark build) |

## How it was run

The scripts run on rig2 under the owner's account, over ssh, as
`powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File`.
[l7-mcp.ps1](l7-mcp.ps1), which both checks load, speaks MCP's
streamable HTTP to `rp` with the URL and the observatory credential
that `session-runner.json` holds as `rp`'s client, and prints tool
results only. The trains are read from `rp.json`.

Every call is a lease tool, a listing, or a call refused at the lease.
The stand-in is renewed right before each refused provider call, so
each refusal is checked while the lease is known to hold.

## Results

### The lease and a second workflow

[day-leases.txt](day-leases.txt), 15:56:51 UTC.

| # | Call | `rp`'s answer | As designed |
|--:|------|---------------|-------------|
| 1 | `list_train_leases` | `{"leases":[]}` | Yes |
| 2 | `acquire_train_lease` on `guide` and `main`, `claim_mount: true`, `idle: "5m"`, holder "L7 day check (stand-in for a night)" | Granted as `lease-27ee31f4`: both trains, their five devices, both cameras, the mount, an idle window of 5 min | Yes |
| 3 | `list_train_leases` | The lease by its handle, with its trains, the mount, its holder and `granted_at`, never by its id | Yes |
| 4 | `renew_train_lease` | `{"idle":"5m", …}` | Yes |
| 5 | `acquire_train_lease` on `main` by a second workflow | Refused: `cover calibrator 'flat-panel' in train 'main' is held by lease lease-27ee31f4 (L7 day check (stand-in for a night))` | Yes |
| 6 | `take_flats {train_id: "main", filters: ["R"], count: 1}`, no `lease_id` | Refused with `rp`'s refusal of its acquire, step 5's text. The run takes that acquire before its first device call ([calibrator-flats.md § The train lease](../../services/calibrator-flats.md#the-train-lease)), and its answer printed 96 ms after step 5's, the renewal before it included | Yes |
| 7 | `list_train_leases` | The stand-in alone: neither refused acquire left a lease | Yes |
| 8 | `release_train_lease` by its id | `{"released":true}` | Yes |
| 9 | `list_train_leases` | `{"leases":[]}` | Yes |

### A dark build

[day-darks.txt](day-darks.txt), 16:07:38 UTC, after `guide-darks` was
installed. `rp` served 93 tools, `build_guide_darks` and
`get_guide_darks` among them.

| # | Call | `rp`'s answer | As designed |
|--:|------|---------------|-------------|
| 1 | `list_train_leases` | `{"leases":[]}` | Yes |
| 2 | `acquire_train_lease` as above | Granted as `lease-296b49ef` | Yes |
| 3 | `renew_train_lease` | `{"idle":"5m", …}` | Yes |
| 4 | `build_guide_darks {train_id: "guide"}`, no `lease_id` | Refused: `cover calibrator 'flat-panel' in train 'guide' is held by lease lease-296b49ef (L7 day check (stand-in for a night))`. The build takes that acquire before it reads the guider or the cover ([guide-darks.md § The train lease](../../services/guide-darks.md#the-train-lease)), and its answer printed 67 ms after step 3's | Yes |
| 5 | `list_train_leases` | The stand-in alone | Yes |
| 6 | `release_train_lease` by its id | `{"released":true}` | Yes |
| 7 | `list_train_leases` | `{"leases":[]}` | Yes |

Both providers answer with `rp`'s refusal behind their own
`acquire_train_lease:` prefix, so the call's name shows twice.

## guide-darks on rig2

`guide-darks` was not installed on rig2 before this check. It was
installed between the two checks, from the installed build's own MSI
and beside `calibrator-flats`, in two scripts, so doctor's report
could be read before anything was fixed:

- **[l7-gd-install-a.ps1](l7-gd-install-a.ps1)**, 16:05:18 to
  16:05:27 UTC ([gd-install-a.txt](gd-install-a.txt)): `msiexec /i`
  with `ADDLOCAL=GuideDarks` (exit 0); a `guide-darks.json` naming
  `rp`'s MCP URL and the guider's URL alone; a loopback hosts line for
  `guide-darks`' public name, beside the other services' line; and the
  `plugins[]` entry
  [guide-darks.md § Registration in `rp`](../../services/guide-darks.md#registration-in-rp)
  gives, added to the live `rp.json`, with the observatory credential
  `calibrator-flats`' entry carries. Then `guide-darks doctor` (1 ok)
  and doctor's read-only report (66 ok, 4 warn, 1 fail), each finding
  about `guide-darks` or `rp`'s new entry for it.
- **[l7-gd-install-b.ps1](l7-gd-install-b.ps1)**, 16:05:43 to
  16:06:59 UTC ([gd-install-b.txt](gd-install-b.txt)): `doctor --fix`
  set `guide-darks`' `server.tls`, `server.auth`,
  `server.advertised_url`, `service_auth` and `guider.auth`, and `rp`'s
  entry's URL (68 ok, 0 warn, 0 fail). `guide-darks` was started and
  `rp` restarted, and both read `Running`, `rp` in four samples 15 s
  apart.

## What this record does not cover

- **The night under leases.** `session-runner` takes the night's lease
  when dusk's wait for safe conditions ends, so only a night shows it
  held from dusk to dawn, its id in `night.json` and on the night's
  calls, and a dark build refused while that lease holds.

That is left to L7.
