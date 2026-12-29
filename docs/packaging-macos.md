# macOS packaging & deployment guide

How to install, configure, and operate the rusty-photon services on a Mac.
macOS distribution is **Homebrew** — per-service binary formulas in the
[`rusty-photon/homebrew-rusty-photon`](https://github.com/rusty-photon/homebrew-rusty-photon)
tap, with `brew services` supervising the daemons the way systemd does on
Linux. A suite `.pkg`, the analogue of the Windows MSI, is not offered:
Gatekeeper blocks an unnotarized one, and it would manage no upgrade or
uninstall. Windows needs its MSI for want of a package manager; on a Mac,
Homebrew is one, and its per-service formulas take the place of the MSI's
feature tree. The Linux guide is [docs/packaging.md](packaging.md), the
Windows guide [docs/packaging-windows.md](packaging-windows.md).

Apple Silicon (arm64) only — Intel macOS is not a target. Homebrew on
Linux is not supported either; Linux machines use the `.deb`/`.rpm`
packages.

## What gets installed

Each service is its own formula, `rusty-photon-<svc>`, installing
`rusty-photon-<svc>` into Homebrew's `bin` plus a `service do` block that
`brew services` turns into a managed launchd service, and the
[third-party notices](packaging.md#third-party-notices) its tarball carries
into the formula's docdir. A meta-formula,
`rusty-photon`, depends on the whole family — the one-command install.
Nothing runs until you `brew services start` it, so install the family and
start only what the machine actually uses:

```sh
brew tap rusty-photon/rusty-photon
brew install rusty-photon                      # the whole family
brew services start rusty-photon-zwo-camera    # start what this box uses
brew services start rusty-photon-ui-htmx
```

The tap name looks like it repeats the org, but that is Homebrew's rule, not a
typo: `brew tap <owner>/<name>` resolves to the repo `<owner>/homebrew-<name>`,
so `rusty-photon/rusty-photon` is the tap living at
`rusty-photon/homebrew-rusty-photon` — a separate repository from this one.

A tap added under its retired name, `ivonnyssen/rusty-photon`, keeps updating
through GitHub's redirect to the org's repository. To move it to the current
name:

```sh
brew untap ivonnyssen/rusty-photon
brew tap rusty-photon/rusty-photon
```

The services and their ports are the same family as on Linux (see the
table in [docs/packaging.md](packaging.md#what-gets-installed)), except
that `svbony-camera` has no macOS formula — see "Camera specifics" below.
The launchd mapping:

| Linux concept | macOS equivalent |
|---|---|
| systemd unit, enabled + started on install | `service do` block; nothing starts until `brew services start` |
| `Restart=on-failure` + 5 s | `keep_alive true` (launchd respawn, ~10 s throttle) |
| `ConditionPathExists=` config gate | inherent — just don't start the service until its config exists |
| shared `rusty-photon` system user | your user (LaunchAgent); `sudo brew services` for a boot-time LaunchDaemon |
| journald | `$(brew --prefix)/var/log/rusty-photon-<svc>.log` |

Alpaca UDP discovery is deliberately not served (same reasoning as Linux);
point clients at `host:port` directly.

The sentinel formula additionally installs `rusty-photon-doctor`
(diagnosis, `--fix` repair, and the TLS + credential lifecycle —
[docs/services/doctor.md](services/doctor.md); there is no separate
doctor formula) and renders `rusty-photon-renew.plist` into its keg —
see [TLS renewal](#tls-renewal) below.

The session-runner formula also installs its first-party workflow
documents in `$(brew --prefix)/share/rusty-photon/session-runner/workflows`,
which its config's `workflows_dir` may name; an upgrade replaces them
with the binary ([session-runner.md § Example
Documents](services/session-runner.md#example-documents)). Its tarball
carries them in `workflows/`, beside the binary.

## Installing

```sh
brew tap rusty-photon/rusty-photon
brew install rusty-photon              # meta-formula → every service
brew install rusty-photon-filemonitor  # or cherry-pick services
```

Start a service and verify it:

```sh
brew services start rusty-photon-filemonitor
curl http://localhost:11111/management/apiversions   # Alpaca services
```

`brew services start` registers the service to also start at login. On a
headless observatory Mac, use `sudo brew services start …` instead — that
installs a boot-time LaunchDaemon that runs without a user logged in (note
it then runs as root, so the config lives under root's home; see
Configuration below).

**Config-gated services** (`sky-survey-camera`, `plate-solver`,
`calibrator-flats`, `session-runner`, `polar-align`, `focus-model`,
`guide-darks`, `exposure-model`, `ap-mount`, `pier-cam`) have no
sensible default config.
There is no launchd condition mechanism and none is needed: simply write
the config first, then `brew services start` it. Started without a
config they exit immediately and launchd respawn-loops them — harmless,
but noisy.

**Serial-device drivers** (`ppba-driver`, `upbv2-driver`,
`gemini-powerbox-adv3-driver`, `qhy-focuser`, `pa-falcon-rotator`,
`pa-scops-oag`, `star-adventurer-gti` and `dsd-fp2`) validate their
hardware eagerly at startup. A device that is missing, held by another
process or not the device configured is logged with the cause and served
as not connected: the service stays up, a client's connect answers
`NOT_CONNECTED` naming the port and the cause, and the first connect after
the device is attached (and its path matches the config — serial devices
appear as `/dev/tty.usbserial-*` / `/dev/cu.*` on macOS) opens it. Nothing
retries in the background before that connect. The cameras and the
network-only services serve with no hardware attached too. `ap-mount` is
gated first: without its config it starts nothing; once the config exists,
a controller that does not answer, over TCP or serial, is served as not
connected the same way, and the first client's connect after it answers
opens it.

Because brew-installed binaries are downloaded by Homebrew's curl (no
quarantine xattr) and Rust's linker ad-hoc-signs arm64 binaries, nothing
here needs notarization or Gatekeeper approval.

## Nightly channel

Every service also has a `-nightly` sibling formula
(`rusty-photon-<svc>-nightly`, meta `rusty-photon-nightly`), regenerated by
CI each time macOS publishes to the rolling
[`nightly` prerelease](packaging.md#nightly-channel) and pointing at that
release's arm64 tarballs. macOS publishes on its own, when its leg passes
and the publish job's macOS steps (the formulas rendered, the tap's token
checked) do; a night it does not — its build fails, GitHub never gives the
leg a macOS arm64 runner, or one of those steps fails — leaves the
formulas and the tarballs at the last macOS publish while the Linux
packages and the MSI move on. The meta-formula downloads the release's
`SHA256SUMS-macos.txt`, pinned to its SHA-256, which only a macOS publish
rewrites, so the other platforms' publishes leave it installable; on a
night macOS does not publish, a meta-formula in the tap that still
downloads the merged `SHA256SUMS.txt` is rewritten to download the macOS
one instead, and nothing else in the tap changes. The two channels
conflict (same installed binary names) — a machine follows one or the
other:

```sh
brew install rusty-photon-nightly      # the family, nightly channel
brew update && brew upgrade            # pick up last night's build
```

Nightly formulas carry the full `<base>+nightly.<datetime>.g<sha>` version,
which Homebrew orders correctly: above the plain `<base>` release, below
the next patch release, monotonic across publishes. The stamp is UTC to
the minute and the numeric token does all the ordering (the `g<sha>`
token none); published stamps can never tie on the minute because
nightly runs serialize and each publish lands well after its stamp is
minted.

**Switching channels / rolling back.** `brew uninstall` the one channel's
formulas, then install the other (configs are untouched by uninstall).
The nightly channel keeps no history; to pin a known-good nightly, rebuild
that commit on a Mac with `cargo ci build-tarballs` and install the
binaries by hand, or wait out the next publish.

## Configuration

Formulas ship no config files. Daemons self-create their config on first
start at `~/Library/Application Support/rusty-photon/<svc>.json` — what
the shared config crate (`directories::ProjectDirs`) resolves on macOS;
there is no `~/.config` here and no `/etc/rusty-photon` symlink. Under
`sudo brew services` (LaunchDaemon, runs as root) the same path is under
root's home: `/var/root/Library/Application Support/rusty-photon/`.

The config-gated services are the exception, as on Linux: they never
write one.

To change settings, edit the file and restart (there is no `systemctl
reload` equivalent under `brew services`; a restart is always safe):

```sh
brew services restart rusty-photon-<svc>
```

`rp`'s self-created config defaults `session.data_directory` to
`~/Library/Application Support/rusty-photon/rp/data` — beside the config,
under the same platform root, since macOS has no systemd `StateDirectory=`
equivalent to provision the Linux `/var/lib/rusty-photon/rp/data`. rp
creates it at startup when it opens the target store, so the account
running the service must be able to write there; under `sudo brew
services` that resolves under root's home like the config does.

A config whose `session.data_directory` holds the Linux path,
`/var/lib/rusty-photon/rp/data`, names a directory your user cannot
create, and rp exits at startup with
`target_store.db_path ...: failed to create parent directory: Permission
denied`. Edit `session.data_directory` in
`~/Library/Application Support/rusty-photon/rp.json` to the path above and
restart.

**sentinel as watchdog**: sentinel discovers the installed
`rusty-photon-*` services from `brew services list` and derives each
restart as `brew services restart rusty-photon-<svc>` — nothing to
configure (see [sentinel.md §Service discovery](services/sentinel.md#service-discovery)).
brew has no `systemctl is-active` equivalent, so post-restart recovery
confirmation is skipped on macOS.

## First wiring: rusty-photon-doctor

The formulas put bytes on disk; doctor wires the configs.
After installing — or later adding — formulas, run once as the user the
services run as (under `sudo brew services`, prefix with `sudo`):

```sh
rusty-photon-doctor          # diagnose (exit 0 clean, 1 = findings)
rusty-photon-doctor --fix    # converge; a re-run shows the clean bill
```

Services pick fixed configs up on their next
`brew services restart rusty-photon-<svc>`.

### TLS renewal

A formula manages exactly one `brew services` daemon (sentinel itself),
so the daily renewal job ships as a plain launchd plist in sentinel's
keg. Arm it once — the formula's caveats print the same commands. The
symlink uses the upgrade-stable opt path, and it must land in
`~/Library/LaunchAgents` because launchd only auto-loads jobs from
there on login:

```sh
ln -sfv "$(brew --prefix rusty-photon-sentinel)/rusty-photon-renew.plist" ~/Library/LaunchAgents/
launchctl bootstrap gui/$UID ~/Library/LaunchAgents/rusty-photon-renew.plist
```

(Headless installs running `sudo brew services` link into
`/Library/LaunchDaemons` and load the system domain instead:
`sudo launchctl bootstrap system /Library/LaunchDaemons/rusty-photon-renew.plist`.) The job
runs `rusty-photon-doctor tls renew` daily at 03:00 — a no-op until
certificates exist and are inside their renewal window. Running services
pick renewed certificates up without a restart (mtime-triggered
in-process reload). Unlike the Linux timer's `Persistent=true`, launchd
does not fire calendar jobs missed while powered off — a machine
habitually off at 03:00 should renew manually now and then
(`rusty-photon-doctor tls renew`); self-signed ten-year certificates
never practically need it.

## Camera specifics

**zwo-camera / zwo-focuser** — each formula's tarball bundles its own
MIT-licensed SDK dylib (`libASICamera2.dylib` / `libEAFFocuser.dylib`,
license installed into the formula's docdir), resolved keg-relative via
`@loader_path` rpaths (the macOS equivalent of the Linux packages'
RUNPATH). `zwo-camera`
additionally depends on Homebrew's `libusb`. No udev, no firmware
uploads — macOS needs no device-permission setup for USB *cameras*.

**zwo-focuser privacy grant** — the EAF is USB-HID, and its SDK dylib
touches macOS HID/Bluetooth frameworks that sit behind a privacy (TCC)
grant. Under `brew services` without one, the process blocks *pre-main*,
inside the dylib's static initializer (a stack sample shows it parked in
dyld's initializer phase) — alive, but silent: empty log, port never
bound. The same binary serves normally when run in a terminal. Grant
the binary access under System Settings → Privacy & Security (Input
Monitoring), or run `rusty-photon-zwo-focuser` once in a terminal to
trigger the prompt, then `brew services restart rusty-photon-zwo-focuser`.
The CI verify leg accordingly holds zwo-focuser to
alive-under-launchd + a foreground serve proof instead of a launchd port
probe; the exact grant UX is confirmed as part of the physical-Mac
validation pass.

**qhy-camera** — QHYCCD's proprietary SDK is linked statically (never
redistributed as files; the mac SDK embeds the camera firmware images
*inside* the library, so there is no firmware file to install either). The formula
depends on Homebrew's `libusb`. A "cold" QHY camera — any camera since its
last power-up — needs its firmware loaded before it shows up as a camera.
On Linux that is udev + fxload (the firmware-install helper); on macOS the
SDK does it inside the service: its first initialisation loads every cold
camera on the bus, and its hot-plug thread loads one plugged in later.
qhy-camera opens the SDK before it takes its USB scan, so a camera cold at
start is served by that start, unless it is still coming back from its
loader when the scan runs; that camera, and one plugged in cold later, is
served from the next reload, as on Linux
([qhy-camera.md](services/qhy-camera.md) C0). This is the SDK's code as
read: no cold camera has yet been plugged into a Mac, and the physical-Mac
validation pass includes one.

**svbony-camera — not available on macOS today.** indi-3rdparty's
`libsvbony` packaging ships no `mac_arm64` blob (Intel/`mac64` only), and
Apple Silicon is the only Mac target this project builds for, so there is
no real SVBony SDK `cargo ci build-tarballs` could ever link against here.
Rather than publish a `SVBONY_SKIP_NATIVE_LINK=1` simulation-only binary as
the "real" tarball, `cargo ci build-tarballs` and `cargo ci brew-formulas` exclude
`svbony-camera` outright — no `rusty-photon-svbony-camera` formula exists
in the tap. Revisit once a verified Apple Silicon blob exists (or SVBony
grants a redistribution license). See
[docs/services/svbony-camera.md](services/svbony-camera.md#packaging) for
the full reasoning.

## plate-solver: ASTAP

Same as Linux: ASTAP is an external runtime dependency — install the
macOS build (+ a star database) from the
[ASTAP site](https://www.hnsky.org/astap.htm) and point
`astap_binary_path` / `astap_db_directory` in the config at it.

## Logs

`brew services` routes stdout/stderr to
`$(brew --prefix)/var/log/rusty-photon-<svc>.log` (one file per service,
both streams).

## Removing

```sh
brew services stop rusty-photon-<svc>
brew uninstall rusty-photon-<svc>          # or the whole family:
brew uninstall rusty-photon $(brew list --formula | grep '^rusty-photon-')
```

If you installed the meta-formula, it holds the services it installed in
both directions:

- While `rusty-photon` is installed, Homebrew refuses to uninstall one of
  its services ("required by rusty-photon, which is currently installed");
  `brew uninstall --ignore-dependencies rusty-photon-<svc>` removes it
  anyway.
- Uninstalling `rusty-photon` on its own uninstalls every service it
  installed as well: Homebrew 7.0.13 and later autoremove a formula that
  came in only as a dependency once nothing depends on it. A service you
  installed by name stays. To keep one that came in with the family, mark
  it before uninstalling the meta-formula:
  `brew tab --installed-on-request rusty-photon-<svc>`. Stop the services
  you run first, as the first line above does: uninstalling removes their
  binaries.

Homebrew never touches runtime-created state (the rpm-erase parity, not
dpkg purge): to fully clean up, delete
`~/Library/Application Support/rusty-photon/` by hand.

## Verifying a build

On a Mac with Rust and Homebrew installed:

```sh
cargo ci build-tarballs                   # per-service arm64 tarballs into dist/<version>/
cargo ci build-tarballs --test            # also the shipped code's unit tests, release-built
cargo ci verify-brew                      # full Homebrew lifecycle against them
cargo ci verify-brew --services filemonitor,zwo-camera --keep
```

`cargo ci build-tarballs` stages the pinned native SDKs (QHYCCD static lib
for the link, pinned in the tools crate's `packaging` module; per zwo
service its one MIT dylib, from the commit `install-zwo-sdk` pins, which
becomes that tarball's payload) and release-builds with the `@loader_path` rpaths — the zwo
services each in their own cargo invocation, so feature unification cannot
re-union their per-device SDK links. With `--test`, which the nightly
passes, it then runs the shipped code's unit tests release-built, as
`build-packages --test` does ([packaging.md](packaging.md#building-packages)),
and stops at a failure. It then writes the
[third-party notices](packaging.md#third-party-notices), which every
tarball carries. `svbony-camera` is skipped entirely
(no confirmed `mac_arm64` SVBony SDK blob — see "Camera specifics" above).
`cargo ci verify-brew` renders the formulas, as `cargo ci brew-formulas`
does, with `file://` URLs into a scratch tap and, per service: install →
`brew test` → the notices in the formula's docdir → `brew services start`
→ HTTP probe → config self-created → stop → uninstall clean — with the
same class exceptions as
`cargo ci verify-packages` (gated services are never started; serial drivers
verify handshake-attempted from the log + config, then the probe, as with no
device attached they serve it not connected; the guider's probe takes
a `503` from `/health`, since it names no device yet; the zwo binaries prove
via `otool` that each loads exactly its own bundled dylib; session-runner's
first-party workflow documents must be in the prefix's `share`). An interrupted
run leaves its scratch formulas installed; the next run refuses to start
and names the commands that remove them. The nightly
`macos` leg runs exactly this pair as its pre-publish gate
(`.github/workflows/nightly-packages.yml`), as does `release.yml` for the
stable channel.
