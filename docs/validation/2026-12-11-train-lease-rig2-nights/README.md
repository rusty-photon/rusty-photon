# rig2's nights under the train lease, and a dark build refused during a run's imaging, 2026-12-09 to 2026-12-11

Stage L7 of the train-leases plan
([the plan](../../plans/archive/train-leases.md#stages)) asks for a night under
leases on a rig, with a dark build refused while it runs. With the
[daytime record](../2026-12-06-train-lease-rig2-day/README.md), this
record closes it.

**Two nights held the night's lease, and a dark build was refused
while an imaging run's lease held the rig.** On the nights of
2026-12-09 and 2026-12-10, `session-runner`'s night schedule took its
lease on both trains when dusk's wait for safe conditions ended, ran
the night's runs under it, and released it after dawn's steps. On
2026-12-11 at 06:11:42 UTC, while an operator's `session-runner` run
imaged Andromeda under a lease of its own with a capture in flight,
`guide-darks`' `build_guide_darks` with no `lease_id` was refused at
its acquire, naming that lease. The run's lease read the same after
the call.

The refusal came under a run's own lease, not under the night
schedule's: the night of 2026-12-10 had no run left 6½ minutes after
its dusk steps ended, and the Andromeda run was started after it. The owner
chose on 2026-12-11 to close L7 with it, the night schedule's lease
being shown by the two nights and the refusal of a dark build under a
night-shaped lease by the daytime record.

This is the fourth kind of record [the index](../README.md) names: a
check a plan's stage asks for on a rig. Its evidence:

- **The nights:** `session-runner`'s log lines that match
  `lease|night schedule|dusk|dawn|run started|run ended|run failed|session ends|stop requested|WARN|ERROR`,
  less its MCP client's progress notifications, unmodified otherwise:
  [night-2026-12-09.txt](night-2026-12-09.txt) and
  [night-2026-12-10-and-the-andromeda-run.txt](night-2026-12-10-and-the-andromeda-run.txt).
- **The refusal:** the script as run,
  [l7-night-darks.ps1](l7-night-darks.ps1), with
  [l7-mcp.ps1](l7-mcp.ps1), which it loads (the daytime record's copy,
  unchanged), and its output, [night-darks.txt](night-darks.txt), from
  which only PowerShell's progress records are left out.

No ConformU run was made: the check is of `rp`'s lease, `session-runner`
and a tool provider, not of an Alpaca device.

## What was tested

| | |
|---|---|
| Rig | rig2: Windows 11 Pro x64 |
| Build | The nightly suite MSI `0.1.0+nightly.202612100137.g615ea3c`, [`615ea3cc`](https://github.com/rusty-photon/rusty-photon/commit/615ea3cc) (`main`), installed by the rig's updater at 02:13 UTC on 2026-12-10, before both nights and the refusal. `guide-darks` installed as in the daytime record |
| Night schedule | `session-runner`'s `night` block: `panel_flats`, then `deep_sky`. Armed at 03:34 UTC on 2026-12-10, when its configuration was written |
| Trains | `main` (imaging) and `guide` (guiding) |
| Time | The night of 2026-12-09: 03:34 to 08:46 UTC on 2026-12-10, and 12:58 UTC at dawn. The night of 2026-12-10: 00:02 to 00:17 UTC on 2026-12-11. The refusal: 06:11:42 UTC on 2026-12-11 |

## Results

### The night of 2026-12-09

[night-2026-12-09.txt](night-2026-12-09.txt). The schedule was armed
at 03:34:06 UTC, after civil dusk, so dusk's steps ran then.

| Time (UTC, 2026-12-10) | `session-runner` | As designed |
|---|---|---|
| 03:34:06.670 | Released the lease of the night of 2026-12-06, whose id `night.json` still held | Yes |
| 03:34:06.686 | Dusk's wait for the roof ended at once, and it took the night's lease: holder "session-runner night 2026-12-09", trains `guide` and `main` | Yes |
| 03:34:06 to 03:35:05 | Dusk's steps under it: the power-up and the camera checks | Yes |
| 03:35:05 to 03:39:20 | `panel_flats` under it; the run failed writing a FITS file ("being used by another process", os error 32) | The lease, yes |
| 03:39:20 to 08:38:11 | `deep_sky` under it, `Complete`; four dithers did not settle in time, and the run went on undithered after each | Yes |
| 08:38:13 to 08:46:13 | No run left: dawn's steps, every daily output cut, then the lease released | Yes |
| 12:58:28 | At dawn: the lease taken again for dawn's last pass and released 56 ms later | Yes |

### The night of 2026-12-10

[night-2026-12-10-and-the-andromeda-run.txt](night-2026-12-10-and-the-andromeda-run.txt).

| Time (UTC, 2026-12-11) | `session-runner` | As designed |
|---|---|---|
| 00:02:15.044 | Dusk: waiting for the roof to read safe | Yes |
| 00:02:15.054 | The roof read safe, and it took the night's lease: holder "session-runner night 2026-12-10", trains `guide` and `main` | Yes |
| 00:02:15 to 00:03:17 | Dusk's steps under it | Yes |
| 00:03:17 to 00:09:39 | `panel_flats` under it, `Complete`: 75 flats | Yes |
| 00:09:43 | `deep_sky` under it, `Complete` at once, imaging nothing | The lease, yes |
| 00:09:48 to 00:17:45 | No run left: dawn's steps, every daily output cut, then the lease released | Yes |

### A dark build refused during a run's imaging

The Andromeda run took its own lease at 01:07:01 UTC
([night-2026-12-10-and-the-andromeda-run.txt](night-2026-12-10-and-the-andromeda-run.txt)):
holder "session-runner run 2026-12-10-andromeda", trains `main` and
`guide`. [l7-night-darks.ps1](l7-night-darks.ps1) makes the one
`build_guide_darks` call only when a live lease holds the guiding
train, since with none the build would take its own lease, and with
the guider idle it would close the cover.

[night-darks.txt](night-darks.txt), 2026-12-11:

| # | Time (UTC) | Call | `rp`'s answer | As designed |
|--:|---|------|---------------|-------------|
| 1 | 06:11:42.522 | `list_train_leases` | `lease-b44a52bf`: holder "session-runner run 2026-12-10-andromeda", trains `main` and `guide`, the mount, `in_flight: true`, last call 06:07:23 | Yes |
| 2 | 06:11:42.629 | `build_guide_darks {train_id: "guide"}`, no `lease_id` | Refused: `cover calibrator 'flat-panel' in train 'guide' is held by lease lease-b44a52bf (session-runner run 2026-12-10-andromeda)`, behind `guide-darks`' own `acquire_train_lease:` prefix. The build takes that acquire before it reads the guider or the cover ([guide-darks.md § The train lease](../../services/guide-darks.md#the-train-lease)) | Yes |
| 3 | 06:11:42.643 | `list_train_leases` | Step 1's lease, unchanged: still in flight, the same last call | Yes |

## What the nights also showed

These are outside L7, and no issue was filed for them:

- On both nights, dusk's camera check found both cameras unavailable:
  `StartExposure` answered `NOT_IMPLEMENTED` on `qhy5iii678m` and
  `qhy600m`, and the nights went on without a retry.
- On the night of 2026-12-09, `panel_flats` failed when a capture's
  FITS file could not be written: the file was "being used by another
  process" (os error 32). The next night's flats wrote 75 frames.
