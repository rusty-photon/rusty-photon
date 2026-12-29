# doctor — Service Design

## Overview

`doctor` is the standalone diagnosis-and-repair tool for a multi-service
rusty-photon install: packages put bytes on disk, services self-create their
default configs, and doctor makes the result coherent. It audits **service
facts** — ports, TLS, auth, service-to-service references, unit wiring — and
never learns device usage (which camera is the guide cam belongs to `rp`).
It reads `rp`'s power map only to tell a device that is powered off from
one that is missing (§Powered-off devices).
[ADR-016](../decisions/016-service-config-ownership-and-doctor.md) records
why a standalone doctor, and not the installers or the services, wires
what spans services.

This document specifies diagnosis (D2), repair (D3), the no-SDK hardware
checks (D4), the per-service doctors (D5), TLS and credential provisioning
(D6a), certificate renewal (D6b) and the ACME flip. A default run examines
the config directory, the platform's service manager, and the host's
device surface (device nodes, USB inventory, udev rules — all read-only),
prints a report, and writes nothing; `--fix` additionally applies the
machine-applicable fixes, runs the provisioning pass, and re-diagnoses;
the `tls`/`auth` subcommands expose provisioning à la carte, and
`tls renew` renews certificates from a platform scheduler. Every packaged
service binary also answers `doctor` itself — its own full-config
validation, plus SDK-side hardware enumeration on the services that link
a vendor blob — and central doctor aggregates those answers into the one
report (§Per-service doctors).

Doctor is a one-shot CLI, not a long-running service: no server, no config
file of its own, no unit. It lives at `services/doctor` (cargo binary
`doctor`) and installs as `rusty-photon-doctor`, riding in sentinel's
package on every platform (there is no separate doctor package).

## Architecture

```mermaid
graph LR
    catalog["derived catalog<br/>services/*/pkg/doctor.toml<br/>(embedded at build time)"] --> doctor[doctor]
    configs["config dir<br/>&lt;svc&gt;.json × N"] --> doctor
    sm["service manager<br/>systemd / SCM / brew"] -->|read-only queries| doctor
    hw["device surface<br/>/dev, sysfs, group db, udev rules<br/>(via rusty-photon-doctor-checks)"] -->|read-only probes| doctor
    svc_up["running Alpaca service<br/>/management/v1/configureddevices"] -->|HTTP query| doctor
    svc_down["installed, stopped service<br/>rusty-photon-&lt;svc&gt; doctor --json"] -->|shell-out| doctor
    power["power box's driver<br/>/api/v1/switch/N/getswitch"] -->|HTTP query| doctor
    doctor --> report["report<br/>text or --json"]
```

Seven inputs, one output. A default run is read-only: config files are
parsed but never written, every service-manager interaction is a query
(`list-unit-files`, `show`), never a verb, and every hardware probe is a
stat, a directory listing, or a read-only inventory query — doctor never
opens a device (a running service holds its hardware; doctor must never
contend for it). Only `--fix` and the `tls`/`auth` subcommands write —
config files through `rusty_photon_config::save`'s atomic path, plus the
pki tree (D6a) — and nothing ever runs a service-manager verb. Doctor's
own network traffic is the HTTP probes of §Aggregation and §The fake-mount
hazard, the power-box reads of §Powered-off devices and, on an ACME
install, the name lookups of `dns.unresolvable` —
all made once, for the final report — plus the ACME order and the DNS
provider's API calls, which only `tls issue --acme`, `tls flip-to-acme`
and `tls renew` make.

### The derived catalog

Doctor's catalog — which services exist, their class, and their default port —
is **derived from the packaging tree, not typed into doctor**. Each
packaged service carries a metadata file, `services/<svc>/pkg/doctor.toml`:

```toml
# Catalog metadata for rusty-photon-doctor (docs/services/doctor.md).
# This service's own unit tests assert these values match its config defaults.
class = "alpaca"  # "alpaca" | "core" | "advertising" — which shared server shape
                  # its config uses
port = 11113      # default port when the config file or server block is absent

# Optional: the unit has no sensible default config and never self-creates
# one — docs/packaging.md's "config-gated" services (ConditionPathExists= on
# Linux; on Windows the service stops itself without its config). Defaults
# to false. Feeds
# `units.config-gated`, `inventory.unit-without-config`'s remedy text, and
# scopes `tls.absent`/`auth.absent` away from a config-gated service's
# expected `FileAbsent` state (§TLS and auth).
config_gated = false

# Optional: a file the service writes beside its config, holding runtime
# state rather than configuration — star-adventurer-gti's mount state
# record, pa-falcon-rotator's sync-offset record, ap-mount's state record. `inventory.unknown-config`
# counts it as the service's own file instead of a misnamed config. A bare
# file name.
state_file = "star-adventurer-gti.mount-state.json"

# Optional hardware identity (§Hardware checks) — present only on services
# that talk to a device.
serial_pointer = "/serial/port"       # config JSON pointer holding the device path
serial_default_unix = "/dev/ttyACM0"  # effective path when the file or field is absent
serial_default_windows = "COM3"
usb_vendor = "0403"                   # USB idVendor, four lowercase hex digits
usb_product = "6015"                  # optional idProduct — omitted for vendor-only
                                      # families (qhy-camera declares 1618 alone,
                                      # since a QHY camera is any 1618 device)
usb_model = "UPBv2"                   # optional product-descriptor substring —
                                      # required where the VID:PID is a generic
                                      # bridge chip shared across devices (FTDI
                                      # FT-X, RP2040, GD32) *and* the descriptor
                                      # names the device; omitted where it names
                                      # only the chip (see qhy-focuser).
                                      # Transcribed from a bus, never from a
                                      # datasheet or a protocol reply: the UPBv2
                                      # publishes "UPBv2 revA" while answering
                                      # `P#` with "UPB2_OK"
serial_gate_pointer = "/transport/kind"  # optional: the serial checks apply only
serial_gate_value = "usb"                # when this pointer holds this value; an
                                         # absent value counts as it, but for a
                                         # config_gated service, which has no
                                         # default transport
```

Everything else is derived from the directory name: the config file is
`<svc>.json`, the systemd unit is `rusty-photon-<svc>.service`, the Windows
service and brew formula are `rusty-photon-<svc>`.

Three guards keep the catalog honest:

1. **Each service tests its own file.** A unit test in each service crate
   (`include_str!("../pkg/doctor.toml")`) asserts the declared port equals its
   own `Config::default()` server port and the class matches the shape it
   embeds (`AlpacaServerConfig`, `ServerConfig`, or
   `AdvertisingServerConfig`). Every service's `server` block **is** one of
   those three shared types rather than a service-local copy of one, so the
   shape a service accepts cannot drift from the shape doctor validates it
   against. A drifted copy would have doctor false-`fail` a key the service
   accepts (rp's `advertised_url`) and, with the `server` block refused,
   skip that service's whole TLS/auth diagnosis. Services declaring serial
   metadata extend the same test: the pointer resolves in their own default
   config shape and the declared defaults equal their `DEFAULT_SERIAL_PORT`
   constants. The config-gated services (below) assert `config_gated`
   is `true` in the same test. `star-adventurer-gti`, `pa-falcon-rotator`
   and `ap-mount` assert their declared `state_file` is the name of the
   record each writes beside its packaged config: the mount state record,
   the sync-offset record and the state record. A drifted copy fails that service's tests, not
   doctor's.
2. **Doctor embeds the files at build time** and a doctor unit test asserts
   the embedded set parses, ports are unique, and the table matches the files.
   That test is load-bearing rather than belt-and-braces: at runtime the
   catalog *skips* an entry it cannot parse, so a malformed file would quietly
   drop one service from every report instead of aborting the run.
   Doctor also embeds the three shipped udev rules
   (`services/*/pkg/90-*.rules`) and asserts each rule-shipping service's
   declared `usb_vendor` equals the `ATTRS{idVendor}` its own rule matches —
   one source of truth for the USB checks, drift-guarded against the rule.
   A third doctor unit test pins `config_gated` against the known set
   (`ap-mount`, `calibrator-flats`, `exposure-model`, `focus-model`, `guide-darks`, `pier-cam`,
   `plate-solver`, `polar-align`, `session-runner`, `sky-survey-camera`) — unlike `usb_vendor`, this one
   is not measured from hardware, so a plain assertion is enough. Another
   pins the declared `state_file`s the same way: `star-adventurer-gti`'s
   mount state record, `pa-falcon-rotator`'s sync-offset record and
   `ap-mount`'s state record are the only ones.
   Three further doctor unit tests pin every declared `usb_model` against a
   table of descriptors transcribed from the fleet's own buses (the Pi rig's
   sysfs `product`, rig2's bus-reported device description): each model must
   match its own device under the same substring comparison the check runs,
   must reject every sibling sharing its VID:PID, and must have a recorded
   descriptor at all. The gatherer reads real descriptors at runtime
   (§The hardware gatherer), but no test can reach a bus, so that table is
   the checked-in record of what the fleet reports. A model invented from a
   datasheet or a protocol reply matches no device on any bus, and the
   check's one way to say so is to call a present device unplugged.
3. **A CI completeness check** asserts every `services/*/pkg` directory
   contains a `doctor.toml`, so a newly packaged service cannot silently stay
   out of the catalog.

USB identity declarations are measured from real hardware (the values a
device reports on the bus), so the code-parity guard cannot cover them;
the vendor-vs-rule assertion, the transcribed-descriptor table above, and the
on-rig verification leg do.
Every device-bearing service but `ap-mount` declares its USB identity. Three of them
declare a VID:PID and deliberately no `usb_model`: `qhy-focuser` is a
GigaDevice GD32 publishing the stock `GD32-CDC_ACM`, `star-adventurer-gti`
is an STM32 publishing ST's stock `STM32 Virtual ComPort`, and
`gemini-powerbox-adv3-driver` is a CH340 publishing the stock `USB Serial`.
Those descriptors name the bridge or the microcontroller rather than the
instrument, so there is no product string to discriminate on. An omitted
model is the honest answer whenever the descriptor carries no device
identity — the check then asserts exactly what the bus can prove, which for
those three is "a device of this family is present". For the first two the
serial-node check carries the sharper identification, since their `by-id`
paths embed the unit's own serial number; the Gemini's CH340 has no serial
number, so its `by-id` name is shared with every other such CH340 and the
driver's own `>H#` handshake is what tells the hub from them
([gemini-powerbox-adv3-driver.md](gemini-powerbox-adv3-driver.md#device-identity)).
`ap-mount` declares no USB identity: its controller's USB port is FTDI's
generic FT232R (`0403:6001`) with FTDI's own descriptors, so an identity
would take any FT232R cable for the controller and fail a controller
served through its RS-232 port by an adapter on another chip. It
declares only the serial pointer, gated on `kind: "serial"`
([ap-mount.md § Command line](ap-mount.md#command-line)).

The catalog (27 packaged services):

| Service | Class | Default port |
|---|---|---|
| filemonitor | alpaca | 11111 |
| ppba-driver | alpaca | 11112 |
| qhy-focuser | alpaca | 11113 |
| sentinel | core | 11114 |
| rp | advertising | 11115 |
| sky-survey-camera | alpaca | 11116 |
| star-adventurer-gti | alpaca | 11117 |
| pa-falcon-rotator | alpaca | 11118 |
| dsd-fp2 | alpaca | 11119 |
| ui-htmx | core | 11120 |
| qhy-camera | alpaca | 11121 |
| zwo-camera | alpaca | 11122 |
| pa-scops-oag | alpaca | 11123 |
| zwo-focuser | alpaca | 11124 |
| svbony-camera | alpaca | 11125 |
| planetarium-bridge | alpaca | 11126 |
| upbv2-driver | alpaca | 11127 |
| guider | core | 11129 |
| plate-solver | core | 11131 |
| gemini-powerbox-adv3-driver | alpaca | 11132 |
| ap-mount | alpaca | 11133 |
| pier-cam | core | 11134 |
| calibrator-flats | advertising | 11170 |
| session-runner | core | 11171 |
| polar-align | core | 11172 |
| focus-model | advertising | 11173 |
| guide-darks | advertising | 11174 |
| exposure-model | advertising | 11175 |

Doctor itself never appears in the catalog: it is a one-shot binary with no
unit and no port. It also has no `pkg/` directory — the packaging rides
entirely in sentinel's: sentinel's deb/rpm assets, MSI
Core feature, and Homebrew formula each carry the `rusty-photon-doctor`
binary and the renewal scheduling for their platform, so the `services/*/pkg`
discovery loops and the catalog completeness check never see a doctor
"service" at all. The packaging guard (`tools/rusty-photon-ci/src/pkg_assets.rs`)
checks the whole delivery contract in its sentinel checks.

### Config-root resolution

Doctor diagnoses one config directory per run, resolved in order:

1. `--config-dir <path>` — explicit, always wins. A path that does not
   exist is an error (exit 2) on every entry point except `tls issue`,
   which creates it: issuance is the one command whose job is
   materializing a tree from nothing (the recommended ACME staging
   rehearsal targets a scratch directory, and the ACME path creates the
   pki tree underneath anyway), while a typo'd `--config-dir` on a
   diagnosis, `--fix`, or renewal run must not silently operate on an
   empty directory.
2. `/etc/rusty-photon`, if it exists (Unix). Packaging ships this symlink
   pointing at the service user's tree
   (`/var/lib/rusty-photon/.config/rusty-photon`), so an operator running
   doctor as root diagnoses the **service user's** configs, not their own
   empty home. A packaged tree that exists but is **unreadable by the
   invoking user is a hard error** (exit 2, "run with sudo"), never a
   fall-through: the tree is 0750-owned by `rusty-photon`, and silently
   diagnosing the operator's own empty config directory instead would report
   every config missing on a healthy rig — and scan polkit rule
   directories it cannot read. A dangling symlink (packages removed) falls
   through to step 3.
3. The platform default the services themselves use —
   `rusty_photon_config`'s resolution (`~/.config/rusty-photon` on Linux,
   `~/Library/Application Support/rusty-photon` on macOS,
   `%ProgramData%\rusty-photon` on Windows).

Step 3 is what makes doctor useful on a dev checkout with no packages
installed.

### Platform inspectors

All service-manager knowledge sits behind one trait with a per-platform
implementation:

- **systemd** (Linux) — `systemctl list-unit-files 'rusty-photon-*'` for the
  inventory and enablement, `systemctl cat <unit>` for the
  `ConditionPathExists=` gate, `SupplementaryGroups=`, and the `ExecStart=`
  binary (the aggregation shell-out target), `systemctl is-active` for
  the run state, and one `systemctl list-units --state=failed
  'rusty-photon-*'` for the failed set (`units.failed`). Polkit facts come from a heuristic scan of
  `/etc/polkit-1/rules.d` and `/usr/share/polkit-1/rules.d` (the vendor dir
  the sentinel packages ship their rule to) for the manage-units action, the
  `rusty-photon-` unit prefix, and the `"rusty-photon"` user literal.
- **SCM** (Windows) — PowerShell over CIM (`Get-CimInstance Win32_Service`,
  not `Get-Service` — only the CIM class carries the image path) for the
  inventory, start mode, run state, and `PathName`.
- **brew services** (macOS) — `brew services list` filtered to
  `rusty-photon-*` formulas for the inventory and run state (its `error`
  status is the failed fact); the shell-out
  binary is the `brew --prefix`-linked `bin/<unit-stem>` when it exists.

Every inspector query runs under a 30 s deadline through
[`rusty-photon-process`](../crates/rusty-photon-process.md) — above
`systemctl`'s own 25 s D-Bus timeout, so when systemd itself is the problem
its error is the one that arrives. A query still running then is stopped
and degrades exactly like one that failed: the fact goes ungathered, never
a hung report.

The inspector reports a platform-neutral inventory (unit name, enabled,
active, failed, the unit's binary, plus platform-specific facts where they
exist);
checks that depend on a fact one platform lacks (systemd conditions, polkit,
systemd's `SupplementaryGroups=`) simply do not run on the other platforms.

### The hardware gatherer

The device-surface knowledge lives in the shared
`rusty-photon-doctor-checks` crate (the similarity between central doctor
and D5's per-service doctors is a library, not a binary). Doctor derives a
probe list from the catalog and the scanned configs — the effective serial
paths, the expected udev rule files, the firmware artifacts — and the crate
gathers `HardwareFacts`, read-only:

- **Paths** — `stat` results (exists, file kind, mode, owner) for every
  probed path. Never an `open`.
- **USB inventory** — per device: vendor:product, the product string, the
  **port path**, and the **serial** when the bus publishes one. Sources:
  sysfs on Linux (`/sys/bus/usb/devices/*/idVendor` …, with `serial`
  beside it; the port path is built from sysfs too, below);
  `Get-PnpDevice` plus
  `DEVPKEY_Device_LocationPaths` and `DEVPKEY_Device_BusReportedDeviceDesc`
  on Windows; `system_profiler`'s USB report with its location id on
  macOS. All of it is cached by the kernel at enumeration, so nothing is
  opened, claimed or reset.

  macOS has two USB reports, and each release lists one of them in
  `system_profiler -listDataTypes`: macOS 15 `SPUSBDataType`, macOS 26
  `SPUSBHostDataType`. A query for the report a release does not list
  succeeds with an empty list — measured both ways on GitHub's runners
  (macOS 15.7.9 and 26.6.2, 2026-10-12), where the unlisted report came back
  empty beside the listed one's devices — so reading `SPUSBDataType` on
  macOS 26 would be an empty bus that is not one. The collector therefore
  reads the listing first and queries the report it names (`SPUSBHostDataType`
  if a release ever lists both). The listing changes only with an upgrade,
  which restarts every process, so a process reads it once and its later
  scans make the one query. The two spell their fields differently
  (`location_id` / `USBKeyLocationID`, `vendor_id` / `USBDeviceKeyVendorID`,
  …) but give one device the same location id, so a port written on macOS 15
  names the same socket on macOS 26. macOS 15's report names Apple's own
  vendor id (`apple_vendor_id`) instead of printing it, and the collector
  reads that as `05ac`; macOS 26's reports a serial a device does not
  publish as `Not Provided`, which the collector reads as no serial. It
  runs `/usr/sbin/system_profiler` by that path rather than looking the name
  up on `PATH`, which can leave out `/usr/sbin`: Bazel's test actions do,
  under `--incompatible_strict_action_env`.

  The port path is the platform's **native spelling**, not a normalised
  invention: a config that names it names one specific host's hardware and
  is not portable across an OS boundary anyway, and a canonical form would
  only be a second thing that can disagree with what the OS says.

  On Linux the native spelling is **udev's `ID_PATH_WITH_USB_REVISION`**
  — `pci-0000:00:14.0-usbv3-0:4.2` is the USB 3 root hub of the
  controller at PCI `0000:00:14.0`, root port 4, hub port 2 — which
  `udevadm info` already shows (the `/dev/serial/by-path/` links use the
  same path without the `v3`). The
  sysfs entry name (`2-4.2`) is **not** the key: its leading bus number
  is handed out in the order host controllers register, so on a host
  with more than one controller two cameras could swap numbers after a
  kernel update and each still look like a valid port. The collector
  builds the spelling from sysfs alone, as udev does — the entry's
  realpath names the controller, its root hub's `version` gives the
  revision (`usbv2` / `usbv3` tell an xHCI's two root hubs apart), and
  the entry name after its bus number is the port chain — so nothing is
  opened. The controller is named as udev's `path_id` names it, from the
  PCI, platform, AMBA, ACPI or Xen ancestors above it; a bus udev names
  that a USB host never hangs off on these hosts (`bcma`, `serio`, …)
  adds nothing, and a controller that ends up with no name, or with
  another's spelling, is a fault (below) rather than another socket's
  port.

  It departs from udev in two places. A root hub's own record, for which
  udev publishes no revision path at all, is spelled with no chain
  (`pci-0000:00:14.0-usbv3`). And where udev names a platform device
  whose instance number the kernel allocated in probe order — the
  `.auto` suffix the kernel adds to exactly those names, as in the
  `xhci-hcd.0.auto` a mainline dwc3 controller creates on a Rockchip
  board — the collector names the device's nearest ancestor that was
  not numbered that way (`platform-fc000000.usb-usbv3-0:1`), because a
  probe-order number is the bus-number problem again. A plain instance
  number is an explicit one and is kept: the Raspberry Pi 5 kernel
  numbers its two `xhci-hcd.N` controllers from the devicetree's `usb`
  aliases, so its spelling (`platform-xhci-hcd.1-usbv2-0:2.1`) is
  udev's unchanged.

  A Linux record whose port cannot be spelled this way is a fault, not
  an inventory entry: a name that is neither a root hub's nor a port
  chain, an entry that sits under no root hub, a root hub whose
  `version` names no revision, a `subsystem` link above it that cannot
  be read, or a controller with no stable name. So is every record under
  two root hubs whose spellings collide — possible only where one stable
  ancestor sits over two `.auto` controllers of the same revision —
  since a spelling two sockets share names neither. A fault whose port
  *could* be spelled — the collision, or a record whose `idProduct`
  could not be read — carries that spelling as its location, so a claim
  on the port finds the fault and its reason; the others carry the sysfs
  entry name as a hint.
  An entry whose link points at nothing is skipped rather than
  reported: the device has left the bus, so it is not there to report.
  An entry that fails to resolve for any other reason (a permission
  error, a link loop) is a fault naming the error, since skipping it
  would quietly shorten the inventory.

  On Windows `DEVPKEY_Device_LocationPaths` is **multi-valued** — a device
  typically publishes both a `PCIROOT(…)`-rooted chain and an `ACPI(…)`
  one, and a device whose descriptor request failed may publish only the
  ACPI form. The collector selects the `PCIROOT(`-rooted element; a device
  with none is not a working device the inventory can place, so it is
  reported as a fault (below) rather than listed without a port.

  The Windows collector lists **present** devices only (`Get-PnpDevice
  -PresentOnly`). When a device goes, Windows keeps its record until a
  cleanup removes it: not present (`CM_PROB_PHANTOM`) and still carrying
  its last `LocationPaths`. A device with no USB serial gets an instance
  id built from its port, so it leaves one such record on every port it
  has left. Read without the filter, each of those records would be a
  fault at its old port, whether that port is now empty or holds
  another device. Measured for ports left empty, on a Windows 11 VM:
  after a camera was moved between ports of its USB controller, the
  query's own problem-code expression, read without the filter, gave
  problem code 45 for every one of the VM's 15 stale USB records, the
  camera's and other devices' alike
  ([the device-claims plan, § D2, spike item 7](../plans/archive/device-claims-and-phd2-camera.md#d2-the-port-path-already-exists-in-this-repo)).

  **A scan has three outcomes, and they must not be confused.**

  - **The inventory** — the devices that are alive and working, each with
    its port. This is all any consumer selects from: a device that is not
    in it is not used, whatever the reason.
  - **Faults** — records the scan found but could not count as working
    devices. They are left out of the inventory, reported so an operator
    can act on them, and **never fail the scan**: one dead device must not
    cost the answer for every working one. What makes a fault, per
    platform:
    - **Windows** — a device whose PnP problem code is non-zero
      (`ConfigManagerErrorCode`): no driver installed, failed to start,
      disabled, or Windows' own placeholder for a device whose
      enumeration failed — `USB\VID_0000&PID_000n`, *Unknown USB Device
      (Device Descriptor Request Failed)* and its siblings, which a
      marginal cable or a dying device leaves behind and which survives a
      reboot. The reason names the code with Device Manager's meaning
      for it, and what Windows lists the device as. Also a record with no
      `PCIROOT(` location path, one whose problem code Windows did not
      report (printed as an empty field — `[uint32]$null` would read as
      `0`, a working device), or one whose instance id does not name a
      vendor and product as four hex digits each.
    - **Linux** — an entry that names a vendor but has no readable
      `idProduct`, which in practice is a device unplugged mid-scan, or
      one whose sysfs name is not valid UTF-8, so its port cannot be
      named. A device whose enumeration fails never gets a sysfs entry at
      all, so Linux cannot report one; the kernel log is the only trace.
    - **macOS** — a device record (one carrying the report's vendor id
      key) whose vendor id, product id or location id cannot be read:
      missing, or not the hex the report prints. It keeps its location
      when that could be read. As on Linux, a failed enumeration leaves no
      node.

    A device on Windows ARM hosts or behind a USB-over-IP client may
    publish no `PCIROOT(` path while working normally; such hosts are
    outside the supported deployment, and their devices are reported as
    faults like any other record the inventory cannot place.
  - **A failed scan** — the collector itself could not run: sysfs
    unreadable, `system_profiler` or `powershell.exe` erroring, timing out
    or returning output that cannot be parsed. Output that cannot be
    parsed is output the query cannot have produced, which is the
    collector's failure rather than a device's. On Windows that is a line
    that is not a `USB\VID_…` record or has fewer than the five
    tab-separated fields the query prints for every record, or — for a
    record the parser reads (not an interface child, ids readable) — a
    problem code that is neither blank nor a number; the error names the
    line. The query replaces control characters in the two fields a
    device or its driver supplies (the bus-reported description and the
    friendly name) with spaces, so a tab or line break in a product
    string cannot add a field or a line and fail the listing. On macOS it
    is a data type listing that names neither USB report, or a report
    that is not JSON or has no list under the data type it was asked for.
    Reading either as a bus with fewer devices would turn a collector
    failure into absence and cable diagnoses. Folded into an empty `Vec`,
    a failed scan would read as "no devices" — indistinguishable from a
    genuinely idle bus, and the wrong answer for any consumer deciding
    what hardware it may touch. So the scan reports
    unavailability explicitly (with neither devices nor faults), and
    `HardwareFacts::usb_present` answers `None` rather than `false` when
    it cannot know. `Ok(empty)` still means a genuinely empty bus.

  Only entries that present as a USB device — they carry a vendor id, or
  their platform equivalent — are considered at all. The collectors pass
  over a great deal that is not a device, silently: Linux
  interface entries (`1-4.2:1.0`) have no `idVendor`, Windows instance ids
  that are not `USB\VID_…` (root hubs among them) are filtered out by the
  query itself and never reach the parser, the parser skips a Windows
  composite device's per-interface children
  (`USB\VID_…&PID_…&MI_nn\…` — the counterpart of the Linux interface
  entries; the composite parent carries the device's ids and port, and a
  driverless interface must not turn a healthy device into a fault), and
  the macOS tree carries non-device nodes. Linux root hubs (`usb1`) do
  carry `idVendor` and are inventoried like any other device.

  **The shell-outs are bounded.** The macOS and Windows collectors invoke
  `system_profiler` and `powershell.exe`, and an invocation that never
  returns is a third state that no failed-vs-empty distinction helps with —
  a wedged child would hang startup rather than produce a result at all.
  Both are run under a 10 s deadline — on macOS one deadline for the listing
  and the report together — through
  [`rusty-photon-process`](../crates/rusty-photon-process.md), which drains
  the child's output while it runs (so a large report cannot wedge a healthy
  `system_profiler` on a full pipe), stops the child and anything it started
  on expiry, and reaps it. Expiry maps to the same unavailable-inventory
  state as a non-zero exit.

  **A simulation build stages the inventory instead of scanning.** A camera
  driver built with its `simulation` feature fabricates cameras that no host
  scan can see, so anything selecting devices by USB port would match none of
  them — and bypassing that selection for simulation builds would leave the
  very join the tests exist to cover untested. The crate's `mock` feature
  therefore enables a **staged inventory**: a JSON document that replaces the
  collector's result wholesale. It is the same affordance as doctor's own
  `--platform-facts` below, at the level a single driver needs, and like that
  flag it does not exist in release builds.

  The document is the three inventory fields of `HardwareFacts` under their
  own names, so the `hardware` object of a facts file captured from a real rig
  can be staged unchanged rather than hand-written:

  ```json
  {
    "usb": [
      {
        "vendor": "1618",
        "product": "c601",
        "model": "QHY600U3G20-20230614",
        "port": "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(14)#USB(1)"
      }
    ],
    "usb_faults": [
      {
        "record": "USB\\VID_0000&PID_0002\\5&27E528BF&0&5",
        "vendor": "0000",
        "product": "0002",
        "location": "ACPI(_SB_)#ACPI(PC00)#ACPI(XHCI)#ACPI(RHUB)#ACPI(HS05)",
        "reason": "Windows reports it not working (problem code 43: Windows stopped it because it reported problems); Windows lists it as \"Unknown USB Device (Device Descriptor Request Failed)\""
      }
    ]
  }
  ```

  **A staged document cannot express a state a real collector could not
  produce**, which is what keeps the affordance from proving things that
  cannot happen:

  - `usb_unavailable` set *and* devices or faults listed is rejected. A scan
    that failed has no opinion about what is on the bus, so the gatherer
    pairs the marker with empty lists; a document claiming both would let a
    test assert on devices from a failed scan.
  - A listed device with no `port` is rejected. A record the collector cannot
    place is a fault, not a device, so a scenario wanting that outcome stages
    it under `usb_faults` and gets the same result the collector would have
    produced.
  - A listed device with no `vendor` or no `product` is rejected. A candidate
    is a candidate *because* it has a vendor id, and one with an unreadable
    product is reported as a fault, so a device in the inventory always has
    both.
  - A fault with no `record` or no `reason` is rejected: doctor prints both,
    so the operator can find the record and knows what is wrong with it. A
    fault's `vendor`, `product`, `model` and `location` are optional — a
    fault is often exactly the record whose identity or port could not be
    read — but when present they follow the device rules below.
  - A failure with no reason is rejected, because doctor prints the reason to
    send an operator at the host fault rather than at a cable.
  - `"usb": null` is rejected. It is neither an empty bus nor an omitted
    key, and no capture produces it — `HardwareFacts` holds `usb` as a
    `Vec`, so a serialized one always carries a list. `"usb_unavailable":
    null` is *not* rejected, and the asymmetry has a reason rather than
    being an oversight: that field is an `Option`, so null there is how a
    **successful** scan serializes, and refusing it would make a healthy
    rig's own facts file unstageable.
  - A document naming **neither** `usb` nor `usb_unavailable` is rejected —
    faults alone do not count, because a scan that found only faults still
    reports its (empty) device list. An empty bus stays stageable —
    `"usb": []` is a state every collector can report, and it is how a
    listed port with nothing in it gets exercised — but it has to be said
    out loud, so that a staging file which failed to be written cannot read
    as an idle bus and let a scenario pass for the wrong reason.
    `usb_faults` may be omitted: a scan that found none serializes `[]`,
    and an older capture without the key meant the same.

  **Blank counts as absent throughout**, and is the more dangerous of the
  two: an empty `port` or `product` matches nothing while reading like a
  device that simply did not match, where a missing key at least looks
  missing. `product`, `port` and `serial` all carry `serde(default)`, so an
  omitted key is silent rather than a parse error — the rejection is what
  makes it loud.

  **`model` and `serial` follow the same rule**: a blank one is rejected and
  `null` is not. All three collectors return `None` for a descriptor they
  could not read, so `""` describes no state any of them reaches — while
  `null` describes one they reach constantly (on `rig2`, not one of the
  three cameras publishes a USB serial), which is what keeps a captured
  facts file stageable as it stands.

  **`vendor` and `product` must be four lowercase hex digits**, the form
  every collector reports: sysfs prints it, the Windows instance id is
  lowercased as it is parsed, and the macOS reader accepts nothing else. The
  mistake this catches is quiet and likely — `Get-PnpDevice` prints
  `USB\VID_1618&PID_C601`, and an id copied from it compares unequal to
  `c601` forever.

  **A padded value is rejected too**, on every device and fault field. Each collector
  stores what the platform reported with nothing around it — the sysfs read
  is trimmed, each `LocationPaths` element is trimmed before the `PCIROOT(`
  one is selected, and a macOS location id is a single whitespace-split
  token — so `" pci-0000:00:14.0-usbv3-0:4.2"` is a state none of them can
  reach, and it compares unequal to `"pci-0000:00:14.0-usbv3-0:4.2"`: the
  same silent no-match, just quieter than a blank.
  Rejected rather than trimmed on the way in, because silently rewriting a
  staged document hides the mistake instead of reporting it.

  Staging **replaces** the USB scan rather than merging with it: a staged
  run makes no USB platform query at all, so the inventory does not depend
  on what is plugged into the machine running it. It bypasses nothing else —
  the same gather still stats the requested paths and reads groups, udev
  rules and COM ports from the host, so only the inventory is staged. (A
  scenario that needs the rest staged too is describing doctor's
  `--platform-facts`, which stages the whole facts document.) The crate owns
  the document and its
  rules; a driver exposes it as a hidden `--usb-inventory <file>` flag under
  its own `simulation` feature as it gains device claims. Doctor,
  `svbony-camera`, `zwo-camera` and `qhy-camera` read the USB inventory: a
  camera driver with a `usb_devices` list places each SDK camera on a port
  from it before it registers or opens anything
  ([svbony-camera.md](svbony-camera.md) U1-U9,
  [zwo-camera.md](zwo-camera.md) U1-U9,
  [qhy-camera.md](qhy-camera.md) U1-U10). The collectors are the same
  for both: a driver takes the USB scan alone (`facts::scan_usb`), without
  the rest of the gather.
- **Serial ports** (Windows) — read in-process from the registry key every
  serial driver registers its ports under, `HKLM\HARDWARE\DEVICEMAP\SERIALCOMM`:
  one value per port, named after the kernel device (`\Device\Serial0`),
  whose string data is the port name (`COM3`). It is the key
  `[System.IO.Ports.SerialPort]::GetPortNames()` reads; reading it directly
  leaves no `powershell.exe` start-up, deadline or language mode between
  doctor and the answer (Constrained Language Mode refuses the
  `GetPortNames()` call outright). A listing has two outcomes:
  - **The ports** — each string value, cut at its first NUL (a driver that
    writes a terminated name into a longer buffer leaves junk after it,
    which would never match a configured port) and trimmed. No name is
    otherwise validated — a driver may register one like com0com's
    `CNCA0`. A value that is not a string, or is blank, names no port and
    is skipped with a `debug!` trail rather than failing the listing for
    every other port (`GetPortNames()` throws on a non-string value). A
    host with no serial driver loaded since boot has no such key at all —
    Windows rebuilds `HKLM\HARDWARE` at every boot — and that is no ports,
    not a failure. An empty listing is what `hardware.serial-node` reports
    as `none present`.
  - **A failed listing** — the key exists but could not be opened, its
    values could not be listed, or it never read the same twice (below).
    `com_ports` is left empty, `com_ports_unavailable` carries the reason
    in Windows' own words (`Access is denied. (0x80070005)`), and
    `HardwareFacts::com_port_present` answers `None` rather than `false`.
    Folding a failure into an empty list would read as "no COM ports" and
    send the operator to plug in a device over a fault on the host.

  **The listing is read until two reads agree.** The values are enumerated
  by index, so a port that arrives or leaves during a read — a hot-plug
  race of microseconds — can shift the indices or end the enumeration
  early, giving a short list that still reads as a success and can be
  missing a port that never changed. Each read opens the key afresh, and
  a read — a missing key included — is trusted once a second read returns
  the same list; a key that changes on each of three reads is a failed
  listing, and a re-run reads it clean.

  Absent from a staged facts file, `com_ports_unavailable` means the
  listing succeeded, so a file written before the marker existed keeps its
  meaning.
- **Identity** — the `rusty-photon` user's uid/gid, its account-level
  supplementary groups (the `/etc/group` member lists that name it), and
  the gid of every group the checks reference (udev `GROUP=` names, unit
  `SupplementaryGroups=` names), from the host's user/group database.
- **udev rules** (Linux) — the content of the *effective* installed copy of
  each expected rule file (`/etc/udev/rules.d` shadows `/usr/lib` and
  `/lib`, same as udev's own precedence).

For hermetic tests, the `mock` feature (the same convention drivers use)
enables a `--platform-facts <file>` flag: the file deserializes into the
inspector's output type and replaces the host queries, so BDD scenarios can
stage any host state on any OS. The flag does not exist in release builds.
A staged facts file may include a `hardware` object; when it does not, the
hardware checks are skipped entirely — a staged file is the whole truth of
its scenario, and probing the real host underneath a mock would make every
scenario's outcome depend on the machine running it. A real (non-mock) run
always gathers. The same rule covers the `dns` object `dns.unresolvable`
reads (§ACME convergence): staged facts list the resolvable public names,
and a facts file without a `dns` object skips that check rather than
resolving real names under a mock.

### Packaged host vs dev checkout

If the inspector finds **zero** `rusty-photon-*` units, the host is treated as
a dev checkout: doctor runs the config-only checks (parse, shapes, ports,
joins, TLS paths) against whatever config files exist, skips the unit-joined
checks, and says so in the report (`mode: "config-only"`). Inventory
mismatch checks (orphan configs, unit-without-config) only make sense against
a package inventory and run only in `mode: "packaged"`.

## Diagnosis — the D2 checks

Every check yields `ok`, `warn`, or `fail` plus a human-readable detail and,
where doctor can suggest one, a concrete remedy as text; a check whose fix is
machine-applicable also plans it for `--fix` (§Repair). Checks are
service-scoped where applicable so the report groups naturally.

### Inventory (packaged mode only)

| Check | Status | Trigger |
|---|---|---|
| `inventory.unit-without-config` | warn | A `rusty-photon-*` unit is installed but `<svc>.json` does not exist. For a self-defaulting service that has never started (it self-creates config on first run) — or its state directory is wrong; for a `config_gated` service (§The derived catalog) it hard-requires a hand-written file and cannot start without one. The remedy names the actual `ConditionPathExists=` gate on Linux, else falls back to the catalog's `config_gated` flag (the only portable signal — Windows/macOS carry no equivalent fact) so the suggestion never wrongly claims a gated service self-creates. |
| `inventory.config-without-unit` | warn | `<svc>.json` exists for a catalog service whose unit is not installed. Leftover from a removed package, or a hand-copied file. |
| `inventory.unknown-config` | warn | A `*.json` in the config dir matches no catalog service, no service's declared `state_file` (`star-adventurer-gti.mount-state.json`, `pa-falcon-rotator.sync-offset.json`, `ap-mount.state.json`), and no known non-service file (`acme.json`; the `pki/` tree is ignored). Catches typo'd filenames that a service will silently never read. A state file is never flagged: the remedy, renaming or removing the file, would destroy the state the service keeps there. |
| `inventory.unit-and-config` | ok | Unit installed and config present — the healthy pairing, reported so an empty report is never mistaken for a clean one. |

### Config parsing

| Check | Status | Trigger |
|---|---|---|
| `config.unreadable` | fail | `<svc>.json` exists but could not be read (permissions, I/O) — a different operator problem than bad JSON, diagnosed under its own name. |
| `config.json-syntax` | fail | `<svc>.json` is not valid JSON. The service will refuse to start (by design — corrupt config never silently resets), and doctor says so before the next night does. |
| `config.server-shape` | fail | The top-level `server` block does not parse under the catalog-declared shape (`ServerConfig` for core, `AlpacaServerConfig` for Alpaca, `AdvertisingServerConfig` for advertising): unknown keys (`deny_unknown_fields`), missing `port` when the block is present, `discovery_port` on a non-Alpaca service, `advertised_url` on a service that advertises nothing, malformed `bind_address`. An absent `server` block is `ok` — the service applies its defaults. |
| `config.checks-skipped` | warn | Companion to a `config.server-shape` failure, naming what that failure cost: with no parsed `server` block, `tls.absent`, `auth.absent`, `tls.paths`, `tls.expiry`, `tls.auth-without-tls`, `auth.mismatch`, every client-target join resolving to this service, and — on an ACME install — `tls.stale-selfsigned-pointer` and `server.advertised-url` all self-limit. Without this row their silence reads as a clean bill of health, which is how an untested TLS configuration hides behind an unrelated parse complaint. |
| `config.known-blocks` | fail | One of the cross-reference blocks doctor joins across fails to parse: sentinel's `operation_watchdog`, rp's `equipment` array / `session` block. Everything else in every file is opaque `serde_json::Value` doctor steps around (ui-htmx's whole file included — its view reads only the retired `drivers` and `sentinel` keys and the `rp` and `survey_camera` targets). |
| `config.retired-keys` | fail / warn | A config still carries a key, or a value, its service retired. It fails where the service refuses to start over the key (`deny_unknown_fields`): sentinel's `services` map (supervision is discovered, not configured), ui-htmx's whole `drivers` override map (rp's equipment roster is the only device source — [ui-htmx.md § Configuration](ui-htmx.md#configuration)), or star-adventurer-gti's `mount.flip_policy.flip_range_hours` (pier side is derived from the CW exclusion zone alone; the service's self-created config wrote the key, so an upgraded install carries it until this fix deletes it), or zwo-camera's `max_adu_reporting` under a former name (`saturation_threshold`, now `sensor_ceiling`; `container_full_scale`, now `zwo_driver`: the service's self-created config wrote the field, and its load refuses a former name as an unknown value). It warns for ui-htmx's `sentinel` block (the web UI restarts nothing; Sentinel's dashboard does), which ui-htmx ignores with a warning: installs an earlier doctor fixed carry the block, and an upgrade runs no doctor. The remedy is deletion — no replacement config exists — except for zwo-camera's `container_full_scale`, which is given its new name. `saturation_threshold`, the default, is deleted rather than renamed: doctor ships with sentinel, so it can meet a zwo-camera from before the rename, which refuses the new names, and both versions read an absent field as the default. pier-cam's `mcp_server_url` and `service_auth` fail too, beside a `site`: pier-cam computes the night from its site and calls nothing of `rp`'s. Without a `site` they are left alone, since the file may be that of a pier-cam from before the keys retired, which needs them. |
| `rp.orchestrator-registration-removed` | fail | rp's config still carries a `plugins[]` entry with `"type": "orchestrator"` or a `session.session_state_file` key — both retired, since orchestrators start their own runs; rp refuses to start over either, naming the same migration. The detail names each offending entry and where runs start (`session-runner`'s `POST /runs`). Like `config.retired-keys`, the remedy is deletion: the fix removes the entry or key. |

Full-config typo detection (a misspelled key in, say, qhy-camera's
`device_overrides`) is **out of central doctor's reach by design**: it knows
only the shared blocks. Each service's own binary — which has the typed shape
— validates its own file (`config.full-shape`, §Per-service doctors), and
doctor aggregates.

### Ports

| Check | Status | Trigger |
|---|---|---|
| `ports.collision` | fail | Two services resolve to the same **effective** port. Effective = the configured `server.port`, else the catalog default. A service is in the collision set when its unit is installed or its config file exists. |
| `ports.discovery-collision` | fail | Two or more Alpaca configs set the same `discovery_port`. The responder is a per-host opt-in for single-driver deployments precisely because N responders collide; two enabled is always a mistake. |

The catalog gives each service one port, its top-level `server.port`.

### Units and privileges (systemd facts; run where the platform has them)

| Check | Status | Trigger |
|---|---|---|
| `units.failed` | fail | The service manager is holding a `rusty-photon-*` unit in a failed state — one row per unit, tagged with the catalog service when the unit runs one. Linux reads it from one `systemctl list-units --state=failed` query (a failed unit is loaded, so the listing sees it, and the alternative is an `is-failed` per unit); macOS reads brew's `error` status, which costs nothing extra. Windows leaves the fact ungathered — a Scheduled Task's last result lives outside `Win32_Service` — and the check then emits no row at all rather than a green one it cannot back up. The case that motivates it is the **renewal one-shot**: a daemon that dies is eventually noticed because nothing answers it, but `rusty-photon-renew` failing means only that certificates quietly stop renewing, and sentinel deliberately does not supervise it (supervising a job would restart-loop a failed 3am run), so its row names that consequence explicitly. Suggestion-only: doctor starts and resets no units. |
| `units.config-gated` | fail | A unit is enabled but its `ConditionPathExists=` file is missing: installed, enabled, and silently inert. They are sky-survey-camera, plate-solver, calibrator-flats, session-runner, polar-align, focus-model, guide-darks, exposure-model, ap-mount and pier-cam — the catalog's `config_gated` services (§The derived catalog) — all of which hard-require a config file. Linux-only: the check reads the systemd fact directly; Windows/macOS installs of the same ten services are covered instead by `inventory.unit-without-config`'s `config_gated`-aware remedy. |
| `sentinel.privilege-path` | fail | Sentinel's unit is installed and no rule under `/etc/polkit-1/rules.d/` or `/usr/share/polkit-1/rules.d/` (where the sentinel packages ship theirs) grants the `rusty-photon` user `org.freedesktop.systemd1.manage-units` for `rusty-photon-*` units — the packaged unit runs unprivileged with `NoNewPrivileges=yes`, so every restart sentinel attempts will be denied at the privilege boundary. The suggestion points at the scoped rule the sentinel deb and rpm ship under `/usr/share/polkit-1/rules.d/`, or one added under `/etc/polkit-1/rules.d/`. Detection is a heuristic (scan for the action id, unit prefix, and user literal in the rules files) and the detail says so. |

### Name joins

Sentinel discovers its services from the platform service manager,
so the one service-name join doctor checks resolves against the **installed
`rusty-photon-*` units** (packaged mode only — the join has nothing to
resolve against on a dev checkout): the watchdog's
`operations.<family>.service`, matched by convention and validated by
nothing at runtime until the 2am 404. (ui-htmx restarts no service and
names none in its config, so it has no name join to check.)

| Check | Status | Trigger |
|---|---|---|
| `joins.watchdog-service` | fail | An `operation_watchdog.operations.<family>.service` names a service with no installed `rusty-photon-<service>` unit — sentinel's discovery will never resolve it, so the watchdog's ladder degrades to notify-only. |

### URL conventions

| Check | Status | Trigger |
|---|---|---|
| `urls.spurious-suffix` | warn | An rp `equipment[].alpaca_url` ends in `/api/v1`. The client appends it itself; doubling it 404s. (Doctor reads `alpaca_url` out of rp's equipment entries and steps around the rest of the block — checking the URL is service wiring, owning the entry is device usage.) Sentinel derives all its URLs, and ui-htmx carries no device URL (rp's roster is its only device source), so doctor checks no other config for the suffix. |

### TLS and auth

| Check | Status | Trigger |
|---|---|---|
| `tls.paths` | fail / warn | A `server.tls` block is present but the cert or key is not an existing **file** after resolving the path the way the service itself will (`TlsConfig::resolved_*_path`, which expands `~`; empty paths and directories are absent) — fail. A **relative** path warns instead: the service resolves it against its own working directory, which doctor cannot know, so presence is not judged either way — the suggestion is absolute paths, which is all doctor ever writes. Readability by the unit's user is not judged here — doctor runs privileged on packaged hosts, so what it can open says nothing of what the service can; `tls.ownership` judges the pki tree's ownership instead. |
| `tls.auth-without-tls` | warn | `server.auth` is set while `server.tls` is absent: HTTP Basic credentials in cleartext on the wire. Legal, but worth a nag — the services' auth scheme is Basic **over TLS**. Fixed by the provisioning pass turning TLS on. |
| `tls.absent` (D6a) | warn | An installed service's config file exists but has no `server.tls` block: it serves plain HTTP. Legal (absent means off), and fixable: the provisioning pass issues a cert and writes the block — on an ACME install (`acme.json` present) the block points at the existing wildcard pair instead, and while that pair is missing the check stays suggestion-only pointing at `doctor tls renew` (§What `--fix` adds). **No config file at all** (`FileAbsent`) grades the same way for any non-`config_gated` service: doctor cannot tell whether the service has simply never started or a working config was deleted, but either way the next (re)start serves plain HTTP — unlike the block-absent case above, this is **unfixable**, since there is no file for `--fix` to write into; the suggestion is to create the file yourself (an empty `{}` is enough — `--fix` provisions `server.tls`/`server.auth` into it from there), or start the service once so it self-creates one, then re-run `--fix`. A `config_gated` service's `FileAbsent` state is expected (it cannot start without an operator-written file in the first place) and stays silent here — `inventory.unit-without-config` / `units.config-gated` own that story. |
| `auth.absent` (D6a) | warn | An installed service's config file exists but has no `server.auth` block: it answers unauthenticated. Same legality and fix as `tls.absent`, including the `FileAbsent` extension above. |
| `auth.mismatch` (D6a) | warn | A client auth block's plaintext password does not verify (Argon2id) against the target service's `server.auth` hash — the client will get 401s. Suggestion-only: hand-set credentials are operator intent, so doctor reports the pair and suggests `doctor auth rotate` to re-align everything to the observatory credential. |
| `tls.ownership` | fail / warn | Unix only, install-wide (no service column). An entry in the pki tree — or `acme.json` / `renew.env` beside the configs — does not belong to the **config root's owner**, the identity the services and the renewal timer run as. Material something reads (the pki directory, `*.pem`, `credential`, `acme-account.json`, and those two files) fails: a service cannot read a key it does not own, so its next start serves no TLS. Anything else in the tree warns, because the ownership sweep skips it too (§Ownership under sudo) — the point of the row is that a mixed-ownership tree is visible in a normal `doctor` run instead of only in a 3am journal. Entries doctor cannot `stat` are not reported: unproven, not wrong. Suggestion-only, but a privileged `--fix` repairs it in passing — its provisioning pass runs the same sweep with the privileges to complete it. |
| `tls.expiry` (D6b) | fail / warn | A configured `server.tls` certificate is **expired or unparseable** (fail — rustls loads an expired cert cleanly and only *clients* reject the handshake, so without this check the failure surfaces as every client erroring at night) or **inside its renewal window** (warn — 30 days for self-signed material, `renewal_days_before_expiry` for the ACME cert). Graded only when `tls.paths` is clean — an expiry verdict beside a failing pair would read as contradictory. Suggestion-only: the fix is `doctor tls renew` (or `tls issue --force` for a cert the renew legs don't own); `--fix` does not renew, because renewal belongs on the platform timer. |

### Client-target joins

Every other D2/D6a check above judges a service against its **own**
config. This family judges the URLs a service's config points at
*another* catalog service — ui-htmx's `rp` target and its
`survey_camera.url`,
rp's `plate_solver.url`, `equipment.mount.guiding.url`,
every `equipment.<kind>[].alpaca_url` entry including the singular
`equipment.mount.alpaca_url`, the URL of each plugin
registration rp dials — an event plugin's `plugins[].webhook_url`
and a tool provider's `plugins[].mcp_server_url` — the guider's
`devices.camera.alpaca_url` and `devices.mount.alpaca_url`, guide-darks'
`guider.url`, pier-cam's `camera.alpaca_url` and `power.alpaca_url`, sentinel's
`operation_watchdog.rp_url` and each Alpaca `monitors[]` entry, and the
MCP clients' URLs of rp — planetarium-bridge's `rp.mcp_server_url`, the
`mcp_server_url` of session-runner, calibrator-flats, focus-model,
guide-darks, exposure-model and polar-align, and session-runner's `events_url`
when set —
against the *target's* `server.tls`/`server.auth`: whether the URL's
scheme, the client's CA trust and its credential match what the target
serves. Without the join, a provisioning pass that turns a target TLS-on
and auth-on would leave every client dialling it over `http://` without
a credential, failing every request, and no service-local check would
say so.

**Resolution.** A client URL joins a target only when its host names
*this* machine (`127.0.0.1`, `localhost`, `::1` — every shipped default) —
doctor diagnoses one config directory, so a different host names a
service in a config file doctor cannot see, and is silently skipped
rather than guessed at. Among the participating scanned services, the one
whose effective port matches the URL's is the target; a URL with no
explicit port, or one that doesn't parse, resolves to nothing. On an
ACME install one more host shape joins: a URL whose host is exactly
`<svc>.<domain>` — `domain` read from `acme.json`, `<svc>` the
port-matched service's own catalog name — because the flip rewrites
client URLs onto exactly those names, and the join family must keep
judging them (and the `--fix` loop verifying its own rewrites) after the
flip. An absent or unreadable `acme.json` keeps the loopback-only shape,
mirroring the aggregation probes' domain handling. Host comparison is
ASCII-case-insensitive throughout, as DNS is — a URL host arrives
lowercased by the parser anyway, but a monitor's discrete `host` field
reaches the join exactly as the config spells it.

| Check | Status | Trigger |
|---|---|---|
| `joins.client-transport` | fail | Any of: the client's scheme doesn't match the target's `server.tls` state (`http` against a TLS-on target, or `https` against a plain-HTTP one) — the connection fails outright; the target's certificate **is** the ACME wildcard while the client's host is loopback — the wildcard's only SAN is `*.<domain>`, so hostname verification fails no matter the scheme; or the scheme matches, the target's certificate is doctor's self-signed CA (not the publicly-trusted ACME wildcard — judged the way `tls.expiry` distinguishes them, by the resolved cert file's name), and the client has no CA-trust field pointed at it (ui-htmx's per-target `ca_cert_path`; the single top-level `ca_cert` of rp, the guider and sentinel; each MCP client's `ca_cert` beside its `service_auth` pair) — the TLS handshake fails validation. Wherever `tls.stale-ca-pin` removes doctor's pins — `acme.json` reads, the wildcard pair exists, and no staging withholding stands — that last leg plans no pin: the client trusts the platform roots there, a pin would cut it off from every service on the wildcard, and `tls.stale-ca-pin` would remove it the next round. (While the withholding stands the fleet stays self-signed, and the pin is what its clients need.) The break is the target's, so it is reported naming the target's `server.tls` cert, with the wildcard pair as the suggestion and no fix. All grade `fail`, mirroring `tls.paths`: a definite break, not a hardware-style installed/enabled split. |
| `joins.client-auth` | warn | The target has `server.auth` set and the client's credential is absent or does not verify (Argon2id) against it — every request 401s. Mirrors `auth.mismatch`'s severity and its asymmetry: an **absent** credential is fix-eligible (the correct value is derivable), a **present but wrong** one is suggestion-only (hand-set credentials are operator intent, so doctor points at `doctor auth rotate`). sentinel's own `service_auth`/`operation_watchdog.rp_url` pair is `auth.mismatch`'s territory already, not this check's, and no check judges an MCP client's `service_auth` pair against rp's `server.auth` — only targets with their own credential field (ui-htmx's `rp` and `survey_camera` blocks, each Alpaca monitor's `auth`, rp's `plate_solver.auth` / `equipment.mount.guiding.auth`, every `equipment.<kind>[].auth` / `equipment.mount.auth`, each `plugins[].auth`, the guider's `devices.camera.auth` / `devices.mount.auth`, guide-darks' `guider.auth` and pier-cam's `camera.auth` / `power.auth`) are judged here. |
| `joins.pier-cam-shared` | warn | pier-cam's `power` block names an output, and another client's config reaches into what pier-cam holds alone ([pier-cam.md § Architecture](pier-cam.md#architecture)): rp's power map lists pier-cam's output (an `equipment.switches[]` entry on the server and `device_number` of its `power`, with its `output` among the entry's `outputs`), so rp's `power_down` cuts the camera in the middle of pier-cam's night; or an rp `equipment.cameras[]` entry or the guider's `devices.camera` is on the server of pier-cam's `camera`, at any `device_number`, since pier-cam restarts that whole service. An output rp's map marks `protected` is named as such, with its reason: pier-cam would switch it off by day. Two URLs name one server when both resolve to the same catalog service (Resolution above), so `127.0.0.1` and `localhost` are one, or, where neither resolves, when their host, without regard to case, and effective port are the same. Report-only: which client lets go is the operator's decision. |

**What `--fix` can and cannot rewrite.** ui-htmx's `rp` block carries
`base_url` + `auth` + `ca_cert_path`, and its `survey_camera` block
`url` + `auth` + `ca_cert_path`, so both checks are fully fix-eligible
there: the scheme is rewritten in place (preserving the
URL's path/query byte-for-byte — round-tripping through a URL parser's
`to_string()` would silently append a trailing `/` to an origin-only URL,
which a client that concatenates a `/`-prefixed path onto its base URL
without trimming would turn into a double-slashed request), the CA path is written from the resolved pki tree, and the
credential is written from `pki/credential` — the same material
`plan_client_wiring` already distributes, following the same "absent gets
it, present is operator intent, never overwritten" contract as every
other D6a client fix. Sentinel's per-monitor entries carry `scheme` +
`auth` (no per-monitor `ca_cert_path` — every monitor, and the watchdog's
`rp_url` alongside them, trusts sentinel's single top-level `ca_cert`, the
same shape rp uses), so the scheme and per-monitor credential are equally
fix-eligible, and a self-signed target with no `ca_cert` set is reported
against that one field with `/ca_cert` as its fix;
`operation_watchdog.rp_url`'s scheme and CA trust are fix-eligible too,
but it carries no separate `joins.client-auth` check — its credential is
the shared `service_auth` pair, `auth.mismatch`'s territory already.
`plan_client_wiring` writes that same `ca_cert` unconditionally, but only
inside `--fix`; reporting it here is what makes a **plain, read-only
`doctor` run** name the gap in the window between a target's TLS being
provisioned and the next `--fix`, instead of leaving it to surface at
night as monitor errors. rp's `plate_solver.url`, `equipment.mount.guiding.url`,
every `equipment.<kind>[].alpaca_url` entry — including the singular
`equipment.mount.alpaca_url` — each event plugin registration's
`plugins[].webhook_url` and each tool provider's
`plugins[].mcp_server_url` share rp's single top-level `ca_cert` field
(the `wire_auth: false` row of `CLIENT_WIRING` in `provision/mod.rs`), not
a per-target one, so `joins.client-transport` is fully fix-eligible for all
of them: the scheme is rewritten in place and `/ca_cert` is written from
the resolved pki tree, same as every other CA-trust fix. Every target also
carries a per-target `auth` field — `plate_solver.auth` /
`equipment.mount.guiding.auth`, every `equipment.<kind>[].auth` /
`equipment.mount.auth`, and `plugins[].auth` — so `joins.client-auth` is
fully fix-eligible for all of them too: an absent credential is written
from `pki/credential` at the target's own `auth` pointer (e.g.
`/plate_solver/auth`, `/equipment/mount/guiding/auth`,
`/equipment/cameras/0/auth`, `/plugins/0/auth`), the same "absent gets
it, present is operator intent" contract as every other client target.
`RpView::equipment_targets`
(`services/doctor/src/scan.rs`) walks the roster generically — any object
under `equipment` carrying an `alpaca_url`, whether nested in an array
(`cameras`, `focusers`, …) or standalone like `mount` — so a future
equipment kind is covered without new doctor code. `RpView::plugin_targets`
is deliberately narrower — the registrations rp actually **dials**
(an event plugin's `webhook_url`, a tool provider's `mcp_server_url`),
not any entry carrying a URL-shaped key: a registration is an opaque
plugin-author surface, and rp interprets a URL and `auth` on
those two entry types alone, so walking by field would file a transport
verdict on a URL rp never calls and offer to write a credential rp never
reads. That scope mirrors rp's own `config::EVENT_URL_FIELD` /
`config::TOOL_PROVIDER_URL_FIELD`; the two must agree, or doctor advises
a fix rp ignores. The guider's two device clients have rp's equipment
shape: each `devices.<kind>.alpaca_url` carries its own `auth`, and both
trust the guider's single top-level `ca_cert` (its `wire_auth: false` row
of `CLIENT_WIRING`), so both checks are fully fix-eligible there too, the
credential written at `/devices/camera/auth` or `/devices/mount/auth`. A
device the guider does not name yet has no `alpaca_url` and joins
nothing. pier-cam's two device clients have the same shape: `camera` and
`power` each carry their own `auth`, written at `/camera/auth` or
`/power/auth`, and both trust its single top-level `ca_cert`, its row of
`CLIENT_WIRING` being `wire_auth: false` too. An absent `power` block
joins nothing. guide-darks' `guider.url` carries its own `auth`, written
at `/guider/auth`, and trusts the top-level `ca_cert` its client of rp
trusts too, so both checks are fully fix-eligible there as well. A
CA-trust gap is
always reported once a target's certificate is self-signed and the
client's CA field is absent, regardless of whether doctor's own
`pki/ca.pem` exists locally yet — only the *fix* is gated, on that
file's presence and on `tls.stale-ca-pin` not removing pins (the table
above), so a from-scratch config dir (TLS provisioned before the CA leg
ever ran) still surfaces the gap instead of silently skipping it.

The MCP clients carry their URL of rp beside the shared
`service_auth`/`ca_cert` pair the provisioning pass writes, so their
registry entries come from that pass's `CLIENT_WIRING` table: the
CA-trust field this join fixes is the `ca_cert` that `plan_client_wiring`
writes (`/rp/ca_cert` for planetarium-bridge, `/ca_cert` for the rest),
and the two cannot name different fields. `joins.client-transport` is
fully fix-eligible for them: the scheme is rewritten in place and the
`ca_cert` written from the resolved pki tree. The scheme rewrite is what
puts the pair to use — `rp-mcp-client` sends the credential only over
`https://`, verified against that `ca_cert` on a self-signed install and
against the platform roots on an ACME one, where no `ca_cert` is written
([ADR-027](../decisions/027-mcp-credentials-ride-https-verified-by-pin-or-platform-roots.md)),
and a TLS-only rp refuses the plain-HTTP connection anyway.
They carry no per-target credential, so `joins.client-auth` files
nothing for them; an absent pair is the provisioning pass's to write.

On an ACME install the hostname-verification leg's fix rewrites the
loopback host onto the target's public name `<svc>.<domain>`. For
URL-shaped fields the scheme and host rewrites compose into a **single**
written value —
byte-preserving on either side of the rewritten part, per the same
no-round-trip rule as the scheme rewrite — and sentinel's per-monitor
`host` field is set directly. Only a loopback host is ever rewritten (a
hand-set name is operator intent, reported but left alone), and an
`acme.json` with `staging: true` withholds the fix while still reporting
the break, naming the staging state — doctor never converges clients
onto a publicly-untrusted certificate; the staging rehearsal
belongs in a scratch `--config-dir`. A target serving the wildcard pair
while `acme.json` is missing or unreadable is still a real break for a
loopback client, so it is reported the same way with the fix withheld —
there is no domain to derive the public name from. The whole join family is driven
from one client-target registry (every URL/CA/auth pointer site in one
table), so the rewrite rules above apply uniformly to every current and
future client target.

Because `joins.client-transport`/`joins.client-auth` read the *target's*
`server.tls`/`server.auth`, and those are themselves written by
`tls.absent`/`auth.absent`'s fixes earlier in the same `--fix` invocation,
a from-scratch install converges within the existing fix-round loop
(§Repair) without any special-casing: round 0 turns the target's server
side on, round 1 (the loop's next iteration re-diagnoses against the
now-updated files) sees the mismatch and rewrites the client.

### The fake-mount hazard (`joins.fake-mount`)

planetarium-bridge serves a virtual ASCOM Telescope for planetarium
apps — it never touches hardware, and slews against it "just succeed"
without moving anything. Wiring it in as rp's real mount would defeat
every motion safeguard rp believes it has (park, limits, slew
completion), so this is graded a **hard failure**, never a warning
([planetarium-bridge.md](planetarium-bridge.md) § Doctor integration).
Never fix-eligible: doctor cannot know which URL the real mount lives
at.

| Check | Status | Trigger |
|---|---|---|
| `joins.fake-mount` | fail | Either: rp's `equipment.mount.alpaca_url` resolves — by the same loopback-host + port join every client-target check uses — to the installed planetarium-bridge (the static leg, `checks.rs`); or the URL's management API (`GET /management/v1/configureddevices`, probed as rp itself would connect: rp's `equipment.mount.auth` or the observatory credential; for https, doctor's CA on a self-signed install and the platform store on an ACME one) reports a device whose `UniqueID` is the locally-scanned bridge config's `device.unique_id` (the probe leg, `aggregate.rs`) — which is what catches a config addressing the bridge by a host name the static join cannot resolve (on an ACME install the static join also covers exact `<svc>.<domain>` names, so the probe's remaining territory is every other name shape, e.g. a rig's `<svc>.rig.<domain>`). The probe is skipped when the static leg already resolved the URL to the bridge, and stays silent when the mount does not answer — liveness is `service.devices`' story. |

### ACME convergence

Once `acme.json` exists, the install's declared state is ACME: every
service serves the shared wildcard pair, clients trust the platform roots
instead of a pinned CA, sentinel probes public `<svc>.<domain>` names,
rp and the tool providers it dials admit theirs to their MCP `Host`
allowlists, and those names resolve on the box. These checks
grade what still diverges from that state and — where the divergent value
is provably doctor's own material — plan the fix that converges it, so a
self-signed install flips with `doctor tls issue --acme`, one
`doctor --fix` run, and the reported hosts entries. The whole family
runs only while `acme.json` is present and readable, and an `acme.json`
declaring the staging endpoint downgrades every check in it to a
suggestion-only `warn` naming the staging state: doctor never
converges a fleet onto a publicly-untrusted certificate — the staging
rehearsal belongs in a scratch `--config-dir`. The one exception is
`tls flip-to-acme --allow-staging`'s own planning, which deliberately
treats a staging install as convergeable (§The flip orchestrator);
nothing reachable from a plain run or `--fix` ever does.

| Check | Status | Trigger |
|---|---|---|
| `tls.stale-selfsigned-pointer` | fail / warn | A `server.tls` block points at material other than the pki tree's wildcard pair while that pair exists on disk (without the pair the fleet is in renewal-recovery territory — `tls.absent`'s suggestion path — and the still-serving self-signed material is all there is, so the check waits). Converged is a **path** judgment against `pki/acme-cert.pem`/`acme-key.pem`, not the file-name convention the trust-model classifiers use: a same-named copy elsewhere is one renewal never rewrites, so it quietly ages out and is reported like any other hand-placed path. The doctor-issued per-service pair — matched by the exact `pki/<svc>.pem` / `pki/<svc>-key.pem` path strings doctor itself writes — fails with a fix rewriting the block's `cert` and `key` onto the wildcard pair: the one flip case where overwriting a present value is exactly intended, expressed as plain string sets so the create-if-absent contract is untouched. A hand-placed foreign path warns, suggestion-only: doctor cannot know the material is not valid for the public name clients dial, so it reports the divergence and the derivable wildcard paths, and the operator decides. |
| `tls.stale-ca-pin` | fail / warn | A client CA-trust field is set on an ACME install (`warn` only under the staging downgrade, like the whole family). The pin replaces the platform trust roots (`tls_certs_only`), so the client rejects the publicly-trusted wildcard outright — a definite break whatever the pin points at. Judged over exactly the fields doctor itself wires: each `CLIENT_WIRING` service's `ca_cert` (sentinel, session-runner, calibrator-flats, focus-model, guide-darks, exposure-model, polar-align, planetarium-bridge's nested `rp.ca_cert`, rp) plus ui-htmx's per-target `ca_cert_path` — one source of truth with the writer, so the two can never drift. Only the doctor-written `pki/ca.pem` path is fix-eligible (a `remove-key` op); a foreign pin is reported suggestion-only — it may be a deliberate private-CA trust. Like the stale-pointer check, it waits for the wildcard pair: before the pair lands, the pin is what keeps the client connected to the still-self-signed fleet. `joins.client-transport`'s CA leg plans no pin wherever this check removes one (§Client-target joins), so neither check's fix is the other's next divergence, and a client dialing a service still on other material is that service's break to repoint. |
| `sentinel.probe-domain` | warn | sentinel's config has no `probe_domain` while the install is ACME: its supervision probes then dial bind-derived hosts, which the wildcard's only SAN `*.<domain>` can never match, so probes against TLS-serving services fail hostname verification. The fix writes `acme.json`'s `domain` — the identical value the aggregation probes already derive. A present value is operator intent and is left alone. |
| `server.advertised-url` | warn | An advertising-class service — rp and the tool providers rp dials (calibrator-flats, focus-model, guide-darks, exposure-model) — has no `server.advertised_url` while the install is ACME: its MCP endpoint's `Host` allowlist then holds only the bind-derived names, which the wildcard certificate can never match, so a client dialing the public `<svc>.<domain>` name is answered 403. For a provider that client is rp, which dials every provider at startup and does not start without them. One row per service. The fix writes `https://<svc>.<domain>:<port>` (the service's own effective port), planned only while a parsed `server` block exists to write into — with no `server` key at all the check still reports, and the `--fix` fixpoint loop converges it one round after `tls.absent`'s fix creates the block. A present value is operator intent and is left alone. |
| `dns.unresolvable` | fail / warn | A derived `<svc>.<domain>` name for a participating service does not resolve on this host (`warn` only under the staging downgrade) — every client and probe dialing it fails before TLS even starts. Report-only (`/etc/hosts` is outside doctor's write surface); the suggestion carries the exact loopback hosts line to paste — loopback, because public DNS alone would make on-box traffic depend on the WAN link and the DHCP lease, against tenets 1 and 2. Like the aggregation probes, this check runs only on the **final** report, never inside the `--fix` fixpoint rounds: it plans no fixes, and a slow or misconfigured resolver must not multiply its timeouts across rounds. A real run resolves through the system resolver (`/etc/hosts` first, DNS behind it — the same path every client dial takes), all names concurrently under one shared deadline with names unanswered in time judged unresolvable — a black-holed resolver costs one deadline in total, not one per service, because a hung diagnosis is the failure mode the aggregation probes' bounds exist to prevent; a staged facts file supplies a `dns` object instead, and one without a `dns` object skips the check entirely, the same whole-truth rule the hardware family follows. All names resolving is reported `ok`, so a clean row is distinguishable from a skipped one. |

### Platform defaults

| Check | Status | Trigger |
|---|---|---|
| `rp.data-directory` | fail | rp's `session.data_directory` does not exist — catches the Linux-path-on-macOS default documented in `docs/packaging-macos.md` — or, on a packaged **Linux** install, exists but is not writable by the `rusty-photon` user rp runs as under systemd, judged from the directory's owner/group/mode. Doctor writes no probe files — the judgment is an ownership heuristic, and the detail says so. Dev checkouts keep the existence-only check (the operator owns their own tree), as do macOS and Windows installs — brew services run as the operator and the MSI's services as LocalSystem, so there is no service user to judge for. (`tls.paths` judges existence only; the pki tree's ownership is `tls.ownership`'s.) |

### Hardware (D4 — the no-SDK checks)

Everything here needs no vendor blob; SDK-side checks
are D5's per-service `doctor` subcommands. One severity rule covers the
whole family: **`fail` when the service's unit is installed and enabled** —
it will start at boot and hit the problem, so this is tomorrow's 2am
failure reported at noon — **`warn` otherwise** (a parked service, or a dev
checkout). A check runs only for services that participate in diagnosis
(config present or unit installed) and declare the relevant catalog
metadata. The host-wide listings are the deliberate exceptions, judged by
the listing rather than by unit state. A USB scan that could not run makes
`hardware.usb-device` **fail** for every service that declares a USB
identity, and a device that is on the bus but not working only ever
**warns** — as the host-level `hardware.usb-fault`, and as a service's own
`hardware.usb-device` when it is that service's device. A dead device is
information for the operator, never a doctor failure. A Windows COM-port
listing that could not be read makes `hardware.serial-node` **fail** for
every service whose serial gate is open: it holds no fact about any
service's device for unit state to weigh, and a warning would let doctor
exit 0 having checked nothing. A device absent from the bus, and a COM port
absent from a listing that was read (an empty one included), keep the rule
above, unless the power-box output that feeds the device reads off: then
the device is powered off, not missing, and the check is `ok`
(§Powered-off devices).

| Check | Platforms | Trigger |
|---|---|---|
| `hardware.serial-node` | Linux, macOS, Windows | The effective serial device — the config value at the catalog's `serial_pointer`, else the platform's declared default — does not exist, or exists but is not a character device (Unix). On Windows: the configured name is not among the host's present COM ports (compared without regard to ASCII case; the detail lists them, or says `none present`). **When the COM-port listing could not be read the check fails, whatever the unit's state, and reports that instead of an absence**, naming the failure and calling it a fault on the host; its suggestion stays on the host — find the port under *Ports (COM & LPT)* in Device Manager (repointing the config if it is listed under another name), fix what the reason names, re-run doctor — and never says to plug the device in: a listing that could not be read says nothing about whether the device is attached. A service with a `serial_gate_pointer` participates only while its config holds the gate value (star-adventurer-gti on `kind: "udp"` has no serial device to check — the same pointer is a UDP port number there, and ap-mount on `kind: "tcp"`, where it is the controller's TCP port). An absent value counts as the gate value, the default transport, except for a `config_gated` service: with no default transport, and no device opened without a config, ap-mount participates only while its config names `kind: "serial"`. No check judges whether a network device answers: doctor makes no connection to one (§Architecture). |
| `hardware.serial-access` | Linux (packaged) | The node exists but the `rusty-photon` user cannot open it, judged from the node's owner/group/mode and the identity the kernel actually grants the process: the user's uid/gid, the unit's `SupplementaryGroups=`, **and** the account's own supplementary memberships from the group database — systemd initializes the process group list from the union, so a node openable only via an account-level membership passes, with the granting mechanism named in the detail (the packaged intent is the unit file; account-level grants are host-local state worth seeing). The fail suggestion distinguishes a membership neither source confers (add `SupplementaryGroups=` to the unit) from a mode/ownership problem (udev-rule surgery). |
| `hardware.usb-device` | Linux, macOS, Windows | No device on the bus matches the service's declared USB identity: `usb_vendor`, plus `usb_product` when declared, plus `usb_model` as a substring of the product descriptor the device publishes on the bus, when declared. The substring is what makes the check honest for devices behind generic bridge chips — the four Pegasus devices all report FTDI's `0403:6015` and the FP2 reports the RP2040's `2e8a:000a`, so VID:PID alone would confuse "the Falcon is plugged in" with "the PPBA is plugged in". The declared value must come from an observed descriptor: a device's serial protocol may name it differently (the UPBv2 answers `P#` with `UPB2_OK` and publishes `UPBv2 revA`), and a model taken from the protocol side matches nothing, which this check can only report as an absent device. The match runs over the **inventory** — working devices only. When no working device matches but a **fault** does (the scan found the device but it is not working — no driver, failed to start, disabled), the detail says so, naming the fault's record and reason instead of the unplugged-cable wording, and the check is **always `warn`**, whatever the unit's state: doctor does not fail because a device is not working, only because the scan failed. A working match takes precedence over a fault, so a dead twin never hides a live device. **When the USB inventory is unavailable the check fails and reports that instead of an absence**, naming the collector failure: a scan that could not run says nothing about whether the device is plugged in, and reporting "not on the bus" from a failed scan sends the operator to look at a cable when the fault is on the host. |
| `hardware.usb-fault` | Linux, macOS, Windows | Host-level, one `warn` per fault the USB scan reported — a record on the bus that is not a working device (see "USB inventory" above for what makes one on each platform): the record's platform name, plus the ids and location it carries when the name does not already spell them out, and the reason. **Always `warn`, never `fail`**, whatever units are enabled: the fault is left out of the inventory, every working device is still inventoried and judged, and the operator decides whether the dead device matters — a service that needs it is already reported by its own `hardware.usb-device` check. Nothing is reported when there are no faults, or when the scan failed (a failed scan reports no faults). |
| `hardware.udev-rule` | Linux (packaged) | For each service shipping a udev rule, against the effective installed copy: the file is missing (`fail`/`warn` per the severity rule); a `GROUP=` it names does not resolve in the host's group database — udev **silently drops the entire rule line** on an unresolvable `GROUP=`, so file presence alone proves nothing (`fail`/`warn`); or the content differs from the packaged copy doctor embeds (`warn` always — an operator override in `/etc/udev/rules.d` is legitimate, but worth surfacing). |
| `hardware.firmware-helper` | Linux (packaged) | qhy-camera's unit is installed but the firmware helper's three artifacts are not all present: `/lib/firmware/qhy/` (directory), `/usr/local/sbin/fxload` (executable), `/etc/udev/rules.d/85-qhyccd.rules` (file). The conjunction is the helper's own idempotency gate — any subset is a partial install that must re-converge — and the suggestion points at `/usr/sbin/rusty-photon-qhy-firmware-install` (proprietary firmware is never packaged, so nothing but this check verifies the operator ran it). |

None of these checks plan a `--fix`: absent hardware cannot be conjured, a
missing group or udev rule is package/host surgery outside config files,
and the firmware helper needs network and root. Every failure carries a
concrete suggestion instead.

## Per-service doctors and aggregation (D5)

The D4 checks stop exactly where a vendor SDK starts: a doctor that linked
every vendor blob would ship every blob, beside the service packages that
ship the same files, and dpkg refuses two owners of one file. D5 crosses
that line from the other side: **every packaged service
binary answers `doctor` itself**, using only what it already links, and
central doctor aggregates the answers.

### The per-service subcommand

```
rusty-photon-<svc> doctor [--config <file>] [--json]
```

Every catalog service binary carries the subcommand. It is additive to the
existing CLI — a plain flag invocation (what the units run) still starts
the service — and the run is strictly read-only: it resolves the config
path the way the service itself does (`--config`, else
`rusty_photon_config::resolve_config_path`), but never materializes the
scaffold or mints identities. Output and exit codes follow central
doctor's contract exactly (text by default, `--json` for the schema, exit
0/1/2), with `mode: "service"` and the service binary's own version in
`doctor_version`.

Two checks, the second only on services that link an SDK, and three more on
the camera drivers with device claims:

| Check | Services | Trigger |
|---|---|---|
| `config.full-shape` | all | The service's config file does not survive the service's **own typed load path** — the same parse a start would perform, `deny_unknown_fields` included, so a typo'd key anywhere in the file is named here (the detail carries serde's path and message). Central doctor knows only the shared blocks; the binary that owns the shape validates all of it. `session-runner` adds the checks its start applies to a parsed file, its `night` block's ([session-runner.md § `night` configuration](session-runner.md#night-configuration)), so its check fails exactly the files its start refuses. `pier-cam` adds the one its start applies to its `data_dir`, that it can be created and written, judged without creating anything ([pier-cam.md § Configuration](pier-cam.md#configuration)). An absent file is `ok` — most services write their defaults on first start, config-gated ones stay inert, and either way there is nothing to validate (central doctor's inventory and `units.config-gated` checks own that judgment). |
| `hardware.sdk-devices` | qhy-camera, zwo-camera, zwo-focuser | The SDK cannot see the hardware: enumeration (`ScanQHYCCD`, the ASI/EAF list calls) errors (`fail` — with the D4 `hardware.usb-device` check this splits "not on the bus" from "on the bus but the SDK is blind", which is the firmware/driver signature), or enumerates zero devices (`warn` — the binary cannot see unit state, so unplugged-on-purpose and unplugged-by-accident are indistinguishable here; the D4 checks carry the unit-aware severity). `ok` lists the models the SDK reports. **Enumeration only, never an open** — an open against a device the running service holds is the camera-lock class of bug, and the subcommand must stay safe to run by hand at any time. |
| `usb-devices.resolve` | qhy-camera, zwo-camera, svbony-camera, with a `usb_devices` list | Each listed entry, judged from this run's own USB scan, SDK enumeration and join — what a start would serve now, not what a running instance holds, since placement is not watched. `ok` once, counting the entries, when every one resolves to a camera; a `warn` per entry a placeholder would hold, with the placeholder's reason: a fault at the port, the device that is there instead, a look-alike, an unrecognised model, or no working camera on the port. `fail` when the USB scan failed — every listed number would be a placeholder — naming the collector's error. An empty list registers nothing and resolves nothing: `ok`, saying so. A camera the driver would fail to open (a ZWO camera's identity read, a QHY camera's CFW probe) is not visible here, because the run opens nothing: the driver's `warn!` and the placeholder's connect error report it. |
| `usb-devices.unlisted` | the same, with a list | One `ok` per camera the join placed on a port no entry lists, naming its port and model, so a camera moved to another port shows here while its old number's `usb-devices.resolve` warns. An empty list names every placed camera. Nothing when every placed camera is listed. Being `ok`, it is counted rather than printed by the text report (§Report): `--json` carries it, and `--devices`' rows show the same cameras as `not listed`. |
| `usb-devices.implicit` | the same, without a list | What the no-list default would serve. With more than one placed camera, one `ok` naming each camera with the number port order gives it, and the paste-ready block of exactly those cameras with what pasting it needs (delete the `devices` map; `qhy-camera`: check the wheels' numbers); nothing for one or none. Being `ok`, it is counted rather than printed by the text report: `--json` carries it, and `--devices` prints the same numbers and block. Whatever the count, a `warn` for each camera the default refuses — a look-alike, naming the collision; an unrecognised model, with its SDK model and the product id the bus shows; a known model with no working record — and for each record of the driver's vendor no camera is placed on, and each fault that could be the camera. A failed USB scan is one `fail`, naming the collector's error, and no block, since a failed scan has no ports. |

The three `usb-devices.*` checks follow the rule central doctor applies to
USB (§Hardware): **a device on the bus that is not working never fails
doctor, and a scan that could not run does.** So they fail only on a failed
scan; a dead device, an empty listed port, a look-alike or an unrecognised
model is information for the operator. A per-service run cannot see unit
state, so central doctor's `fail` for an installed, enabled unit's absent
device stays with `hardware.usb-device`. They need a configuration that
loads, to know whether there is a list, and an SDK that enumerates, to join:
when either is missing, `config.full-shape` or `hardware.sdk-devices` says so
and these three are not run.

Per-service checks plan no fixes — machine-applicable repair is a
central-doctor concern, so `--fix` semantics live in exactly one binary.

A camera driver with device claims also answers `doctor --devices`: instead
of the report, a listing of every camera of its SDK on the bus by USB port,
and a paste-ready `usb_devices` block. It holds to the same rules —
read-only, enumeration only, never an open — and the same exit codes, and
it is text only. `svbony-camera`, `zwo-camera` and `qhy-camera` have it
([svbony-camera.md](svbony-camera.md) U8, [zwo-camera.md](zwo-camera.md) U8,
[qhy-camera.md](qhy-camera.md) U8), and closes its listing with
`usb-devices.resolve`'s verdicts, the one thing the listing does not already
show: its rows and notes say what the other checks say. The listing, its
paste-ready block, the join that places each camera, the port order it is
printed in, and the list entry with its validation are shared code in
`rusty-photon-doctor-checks`' `claims` module, beside the inventory they
read.

The shared machinery — schema, check constructors, config-load harness,
text/JSON rendering, exit-code mapping — lives in
`rusty-photon-doctor-checks` (the similarity between central doctor and
the per-service doctors is a library, not a binary). That crate is the
**canonical home of the report schema**, and central doctor re-exports it;
a service's subcommand is its clap variant plus a closure handing its typed
load to the shared runner.

### Aggregation — the two probe paths

On a packaged host, central doctor extends its diagnosis through each
installed service, and the two paths are naturally exclusive:

- **Unit active** → the service already enumerated its hardware at
  startup, so doctor asks it over HTTP: `GET
  /management/v1/configureddevices` against the service's effective port
  (Alpaca-class services only — core services expose no management API and
  are fully covered by the config-side checks). The connection follows the
  service's own config: HTTPS when its `server.tls` is set, the
  observatory credential when `server.auth` is on. The dialled host and
  the root of trust come as a pair from the install's TLS story: a
  self-signed install is probed at `localhost` (a SAN of every
  doctor-issued cert) verified by doctor's own CA, while an ACME install
  (`acme.json` present) is probed at the service's public name —
  `<service>.<domain>` from `acme.json`'s `domain`, the same shape
  sentinel's `probe_domain` dials — verified by the platform trust store,
  since the wildcard's only SAN is `*.<domain>` and can never match
  `localhost`. An unreadable `acme.json` keeps the self-signed shape
  rather than guess at names. `service.devices` reports the inventory; an
  active unit that does not answer its own port is a `fail` (that is
  tomorrow's 2am failure); an authenticated endpoint doctor holds no
  credential for is a `warn` — the answer proves liveness but not
  inventory.

  **A placeholder is reported as one, not as a device.** A camera driver
  with device claims holds a listed number it cannot serve with a
  placeholder, which `configureddevices` lists under its entry's name like
  any device. Its `UniqueID` has one fixed form, `placeholder:<service>:<port>`
  (`placeholder:qhy-camera:CFW-<port>` for a declared wheel), so
  `service.devices` leaves it out of the `ok` inventory and reports each as
  a `warn` of its own — *Camera #1 is a placeholder for `<port>`, not a
  camera: run `rusty-photon-<service> doctor --devices --config <file>` for
  the reason*. The command names the config file doctor judged, so it reads
  the service's list rather than whichever config the operator's shell would
  resolve, and the binary the service manager recorded, so it runs with no
  `PATH` entry (a path that holds a space is quoted). A placeholder never
  re-scans, so when doctor's own USB scan holds a working device on that
  port — a hub powered on after the service started, or the look-alike that
  made the placeholder — the detail says what the scan shows there and sends
  the operator to the driver's `doctor --devices` to learn whether a restart
  would place it: it enumerates in a fresh process, as a restart does.
  `configureddevices` does not
  carry a placeholder's reason, and not every reason yields to a restart: a
  look-alike or an unknown model stays a placeholder, and a service whose own
  scan failed re-scans and places the camera by itself. The `ok` names the other devices, and is still reported when
  every device is a placeholder: the service answered, so it is alive. A
  camera the no-list default refused is not registered at all, so a running
  service cannot show it; `<service> doctor --devices`, which opens nothing,
  names it.
- **Unit installed but not active** → nothing holds the device, and this
  is precisely the case being debugged: doctor shells out to the unit's
  own binary — the path the service manager records (systemd `ExecStart=`,
  the SCM image path, the brew formula bin), `doctor --json --config
  <dir>/<svc>.json` — and merges the returned checks into the report with
  the `service` field set. The parse is permissive in both directions:
  unknown fields, statuses, and ops degrade instead of refusing. A binary
  that predates the subcommand (version skew across nightlies) fails the
  shell-out without producing a report; that is a
  `warn` under `service.doctor-probe` naming the skew, never a `fail` —
  an old binary is not a broken rig.

Both paths are bounded: the HTTP probe by a 15 s whole-request deadline,
the shell-out by a one-minute one (an SDK bus scan takes seconds), at whose
end the child and anything it started are stopped and reaped. A
timeout is reported under the same names — an answer that never comes is
a diagnosis, not a crash — and the `service.devices` fail detail carries
the request's full cause chain (a refused connection, a failed TLS
handshake, or the deadline by name), because reqwest's own message reads
"error sending request" for all three.

The HTTP bound is sized for a *loaded* host, not a healthy one: a live
service answers in milliseconds and a dead port refuses at once, so the
deadline only ever runs out against a service that accepts the connection
and never answers — or against a host too busy to complete a request. On
Windows the second case is real: the OS takes ~2 s to report a loopback
refusal. Measured on a 4-vCPU Windows host under CPU contention (64 fresh probe
processes against a live listener, 32 busy-loop hogs), a single probe
took up to ~4.8 s end to end where the same host idle takes ~0.3 s and
Linux ~0.05 s — so a 5 s deadline misreported live services as dead
under CI load; 15 s keeps 3× headroom over that measurement.

For hermetic tests the mock seam extends accordingly: staged unit facts
carry the binary path (BDD points it at a stub that emits a canned
report), and the HTTP probe targets whatever port the staged config
declares, so a scenario can stand up a stub management endpoint.

## Powered-off devices

A rig on the daily power cycle keeps its devices off whenever nothing
needs them, so in the day a device missing from the bus is the normal
case, not a fault
([daily-power-cycle.md](../plans/archive/daily-power-cycle.md#decisions),
decision 9). Before doctor reports a device missing, it reads the
power-box output that feeds the device, from the box's own driver, and
judges the check by what it reads:

- **Off:** the check is `ok`. Its detail says the device is powered off
  and names the output that reads off, ahead of what the check found.
- **On:** the check keeps its verdict, since the device should be there,
  and its detail adds that the output reads on.
- **Not read:** the check keeps its verdict, and its detail adds why the
  output could not be read. A power box doctor cannot read says nothing
  about the device.

The reading needs no schedule and keeps no state, so it holds after an
`rp` restart, and a device that dies in the day on an output that reads
on is reported at once.

### The checks it covers

Each check below has one verdict that a device is missing, and the
reading judges that verdict alone:

| Check | The verdict | The devices looked up |
|---|---|---|
| `hardware.usb-device` | No working device on the bus matches the service's identity | Every roster device on the service |
| `hardware.serial-node` | The serial device does not exist, or the COM port is not among the host's | Every roster device on the service |
| `hardware.sdk-devices` | The SDK enumerates zero devices | Every roster device on the service |
| `usb-devices.resolve` | No working camera is enumerated on a listed entry's port | The roster camera at the entry's number |
| `service.devices` | A placeholder holds a listed number, on a port where the host's USB scan shows no working device | The roster device of the placeholder's type at its number |

Every other verdict of these checks keeps its own: a scan or listing that
could not run, a device on the bus that is not working, a node that is
not a character device, an SDK enumeration that errors, and a listed port
that holds another device, a look-alike or a model the driver does not
know each say something a cut output does not explain.

A placeholder stands in for a camera, or a camera's wheel, that its
driver could not place when it started, and a camera that was off then is
one: its driver serves the placeholder until the driver restarts. So a
placeholder whose device's output reads off is reported as powered off,
and its detail says that dusk's `power_up`, which restarts the service
once the output is on, places a camera (or wheel) that was only off
([session-runner.md § Night Schedule](session-runner.md#night-schedule)).
A placeholder whose port the host's USB scan shows holding a working
device is not judged: that device is on the bus, so the placeholder
holds the port for a reason a cut output does not explain, and the
driver's `doctor --devices` names it.

### Finding a device's outputs

Doctor reads both halves of the lookup from `rp`'s config
([rp.md § The power map](rp.md#the-power-map)):

- **The roster:** each device's `id`, `alpaca_url` and `device_number`
  (0 when the entry leaves it out, as `rp` reads it), under
  `equipment.<kind>[]`, and the mount's under `equipment.mount`, whose id
  is `mount`. A device is on a service when its `alpaca_url`
  joins that service by the client-target joins' rule (§Client-target
  joins, **Resolution**): a loopback host, or on an ACME install the
  service's own `<svc>.<domain>`, at the service's effective port. A
  device on another host is on no service doctor scans. Its kind gives
  its ASCOM device type (`cameras` a `Camera`, `filter_wheels` a
  `FilterWheel`, the mount a `Telescope`, and so on), which a check about
  one device matches, ignoring ASCII case, together with its number.
- **The power map:** `equipment.switches[].outputs[]`, each output's
  `name` and the roster ids in its `devices`.

A device is powered off when an output that lists it reads off. A device
may sit on several outputs, its 12 V on one and the hub its USB runs
through on another, and a cut of either can take it off the bus, so one
output reading off is enough. A check about the whole service is `ok`
only when every roster device on the service is powered off: a device
whose outputs read on, or one the power map puts on no output, should
still be there, and the detail names it. A check none of whose devices
the power map puts on an output, and one whose service no roster device
is on, keep their verdict with nothing added: there is no output to read.

### Reading an output

Doctor reaches the power box's driver as `rp` does: at the `switches[]`
entry's `alpaca_url` and `device_number`, with the entry's `auth`, else
the observatory credential, and for `https` trusting doctor's CA on a
self-signed install and the platform store on an ACME one, as the
fake-mount probe connects. Over the Alpaca API it asks `maxswitch`, then
`getswitchname` for each switch until one names the output exactly, as
`rp` matches names, then `getswitch`. Each request is bounded by the
devices probe's 15 s deadline (§Aggregation).

An output is not read, and its detail says which, when:

- the entry's URL does not parse;
- a request fails or outruns its deadline;
- an answer is not a success, or does not parse;
- the driver answers with an Alpaca error. A driver that is not
  connected answers `0x407`. Doctor never writes `Connected`: a default
  run is read-only, and `Connected` is shared by every client of the
  device. `rp` keeps its power boxes connected;
- no switch carries the output's name.

Each output is read at most once in a run, and only for a check that
needs it, so on a rig whose devices are all present doctor sends a power
box nothing. The reading runs once, for the final report, after the
aggregation probes, whose merged checks it reads. Like them, it never
runs on a `--fix` round.

### Per-service checks

A per-service doctor knows nothing of `rp`'s config. Central doctor
applies the reading to the checks it merges, and a per-service doctor run
by hand reports a missing device as it always does. A check whose verdict
is a missing device carries `absent` in the report (§Report): `{}` when
the verdict is about the service's device, `{device_type,
device_number}` when it is about one device. Central doctor finds the
checks to judge by that field, its own included, and never by their
wording. A report from a binary that predates the field carries none, and
its checks are merged as they are.

## Repair — `--fix` (D3)

`doctor --fix` runs the same diagnosis, applies every **machine-applicable
fix** the checks planned, then re-runs the diagnosis and reports the
post-fix state. The loop an operator runs after installing packages is:
services self-create their defaults, `doctor --fix` makes the install
coherent, done. Each platform's packaging guide walks an operator through
it ([Linux](../packaging.md#first-wiring-rusty-photon-doctor),
[Windows](../packaging-windows.md#first-wiring-rusty-photon-doctor),
[macOS](../packaging-macos.md#first-wiring-rusty-photon-doctor)).

A fix is planned only where the correct value is derivable, not a judgment
call:

| Check | Fix `--fix` applies |
|---|---|
| `ports.collision` | Move each colliding service whose configured port differs from its catalog default back to that default — but only when the default itself is free among the effective ports. A collision between judgment-call ports (two services deliberately moved to the same custom port) gets a suggestion, not a fix. |
| `config.retired-keys` | Delete the retired key (sentinel's `services` map; ui-htmx's `drivers` map and `sentinel` block; star-adventurer-gti's `mount.flip_policy.flip_range_hours`; pier-cam's `mcp_server_url` and `service_auth`; zwo-camera's `max_adu_reporting` when it names the default as `saturation_threshold`), or give a renamed value its new name (zwo-camera's `container_full_scale`, now `zwo_driver`). |

Everything else stays suggestion-only: a `ConditionPathExists` gate needs a
hand-written config, a `discovery_port` collision is operator intent (which
host keeps the responder?), and rp's `session.data_directory` is a placement
decision. Missing TLS material and absent `tls`/`auth` blocks are not
suggestion-only: the provisioning pass (next section) conjures them.
`--fix` also never *generates* config — device targets come from rp's
roster, never from doctor-written entries (see
[ui-htmx.md § Configuration](ui-htmx.md#configuration)).

Write mechanics:

- Fixes are grouped per file and applied as one read-modify-write through
  `rusty_photon_config::save` — the same atomic
  temp→fsync→rename→fsync-dir path the services' own setup pages save
  through,
  so a crash mid-fix never corrupts a config. Every field doctor does not
  touch is preserved — the mutation is on the raw JSON value, not a typed
  round-trip — though `save` normalizes formatting to the same
  pretty-printed shape a setup page's save writes.
- The write preserves the replaced file's **owner and mode** across the
  rename's inode swap. On a packaged Linux install the config root is
  `0750 rusty-photon:rusty-photon`, so doctor runs under sudo — without
  the preservation every fixed config would come out root-owned and
  unreadable by its service. A failed chown aborts the write rather than
  proceeding: dropping the service user's access is worse than not
  writing at all.
- Doctor reads files directly and holds no override layers, so a fix can
  never bake a transient value into a file.
- **Services may be running while `--fix` writes** — that is the canonical
  install flow, so doctor warns rather than refuses: atomic renames make
  corruption impossible, and the residual race (a service's own
  setup-page save landing between doctor's read and write loses one of the
  two writes) is called out on stderr in packaged mode with the advice to
  re-run doctor afterwards. Services read config at startup, so applied
  fixes take effect on each service's next restart.
- `--fix` is **idempotent**: the post-fix diagnosis plans no further fixes,
  and a second `--fix` run applies nothing.

### One service at a time — `--service`

`doctor --fix --service <name>` limits what `--fix` writes to the named
service, by its catalog name; the flag repeats for more than one. It serves
an operator who adds a service to a running rig and wants the others left as
they are until a restart of each suits.

- **Written**: the named services' config files (every fix this section and
  the next describe, their client blocks and client URLs included) and their
  certificate pairs. What the whole install shares is created only when
  absent, as on any `--fix` run: the CA and the observatory credential. The
  pki tree's ownership is aligned as after every provisioning pass.
- **Not written**: any other service's config file, or a certificate pair for
  it. A client is aligned with its target's state as the target's file has
  it, so naming a client of a service that already serves TLS and requires
  auth wires the client alone.
- **Reported**: the whole install, exactly as without the flag. Findings on
  the other services stay in the report with their fix plans, and count
  toward the exit code. Turning TLS on for a service whose clients are not
  named therefore reports each of those clients as a failing
  `joins.client-transport` and exits 1: they break once the service
  restarts, and naming them too, or a later plain `--fix`, wires them.
- **Refused**, with exit 2 and nothing written: a name no service has, or a
  service with no config file (there is nothing to write into: start the
  service once, or write the file). One such name refuses the whole run, and
  the message lists each. A file that exists but cannot be parsed is not
  refused; its read-level check fails as usual, and nothing is written to it.
- `--service` without `--fix` is a usage error (exit 2): the flag limits
  writes, and a default run makes none.

## Provisioning — TLS and the observatory credential (D6a)

Doctor owns the TLS and credential lifecycle. The provisioning code —
self-signed issuance, ACME, DNS-01 — lives inside doctor as modules; the
serving half every service links is the `rusty-photon-tls` crate, which
carries none of the provisioning dependency tree (`instant-acme`; the
Cloudflare DNS calls go straight through the workspace `reqwest` client).
rp has no certificate or password subcommands: issuing certificates and
hashing passwords are doctor's.

### The pki tree

All TLS material and the credential live under **`<config-root>/pki`** —
the same resolved config root as the service configs (`--config-dir` >
`/etc/rusty-photon` symlink > platform default), so a scratch `--config-dir`
scopes provisioning the same way it scopes diagnosis, and on a packaged
Linux host the tree is `/var/lib/rusty-photon/.config/rusty-photon/pki`.
One tree, one symlink, one thing to back up. (A `server.tls` block that
points at material outside it keeps working: `tls.paths` checks the
configured paths, wherever they point.)

```
<config-root>/
  pki/
    ca.pem            # self-signed CA, 10-year validity, create-if-absent
    ca-key.pem        # 0600
    <svc>.pem         # per-service cert, 10-year, SANs: hostname + localhost + extras
    <svc>-key.pem     # 0600
    credential        # observatory credential plaintext, 0600 — the canonical copy
  acme.json           # ACME account/config state (0600), alongside the configs
```

Every issued certificate carries a Subject Key Identifier, and every
service cert also carries an Authority Key Identifier pointing at the
CA's SKI — RFC 5280 §4.2.1.1/§4.2.1.2 compliance that strict verifiers
(e.g. Python 3.13's default `VERIFY_X509_STRICT`) require.

Key files and `credential` are `0600` and owned by the service user on
packaged hosts (doctor runs privileged there and chowns what it writes).
Each file in the tree, and `acme.json`, is written whole through
[`rusty-photon-atomic-file`](../crates/rusty-photon-atomic-file.md):
keys, `credential`, the ACME account and `acme.json` restricted (`0600`
from the moment they exist), certificates readable. Each is staged beside
its path and renamed over it, so a crash never leaves a truncated key, and
a symlink at the path is replaced, never written through.
The CA is **never regenerated** while `ca.pem` exists — replacing it
invalidates every distributed trust anchor, so that is an explicit operator
act: delete `ca.pem` and `ca-key.pem`, then `doctor tls issue --force` so
every service pair is re-issued from the new CA (without `--force` existing
pairs are kept and still chain to the old CA), and redistribute the anchor.

### The observatory credential

One credential for the whole observatory:
username **`observatory`**, password minted with ≥128 bits of entropy. The
canonical plaintext copy is `pki/credential`; because doctor mints it, it
can write **both forms everywhere they belong**:

- the **Argon2id hash** into each installed service's `server.auth`;
- the **plaintext** into each client auth block, alongside the CA path
  each client trusts. The blocks are of two kinds:
  - the shared `service_auth` pairs, written by the provisioning pass
    (`CLIENT_WIRING`): sentinel's, the MCP clients' (session-runner,
    calibrator-flats, focus-model, guide-darks, exposure-model, pier-cam,
    polar-align) and
    planetarium-bridge's under its `rp` block;
  - the per-target `auth` blocks beside a client's address of another
    local service, written by `joins.client-auth`'s fix
    (§Client-target joins): rp's equipment entries, plate solver, guider
    and plugins, the guider's devices, guide-darks' guider, pier-cam's
    camera and power box, ui-htmx's
    `rp` and `survey_camera` targets, and sentinel's monitors.

`rp` has no shared pair. The provisioning pass gives it only the CA path,
into its own top-level `ca_cert` (rp.md §Configuration), which an
`https://` target signed by the observatory CA requires. Its
outbound clients carry a credential per target: the observatory
plaintext where the target is a local service requiring auth, written by
`joins.client-auth`, and the operator's own for anything else.

`doctor auth rotate` overwrites `pki/credential` with a fresh mint and
re-runs the same distribution, overwriting present blocks: the new hash
into the `server.auth` of every installed service that has a config
file, and the new plaintext into
every shared pair and every per-target `auth` whose address resolves to
a local service. A per-target `auth` for an address that is no local
service is the operator's credential for someone else's device, and
rotation leaves it as it is. An installed service with no config file —
a config-gated one the operator has not configured, or one never started
— is passed over: it has no `server.auth` to rotate, and the provisioning
pass writes the current credential once its config exists. A config
file that exists but cannot be read, is not valid JSON, or has a
`server` block its service refuses stops rotate before it mints: it
names the file and exits 2 with nothing changed, since that service and
the clients aimed at it would end on different credentials. Fix the file
(`config.unreadable`, `config.json-syntax` or `config.server-shape` says
what is wrong), then rotate. Services pick the new `server.auth` up at
their next restart (rotation is operator-initiated and rare — no reload
machinery). A forgotten credential is recovered by reading
`pki/credential`, or by rotating.

### What `--fix` adds

After the config fixes, `--fix` runs the provisioning pass over every
installed service, or over the ones `--service` names
(§One service at a time). The pass is **ACME-aware**: when
`<config-root>/acme.json` exists the install has flipped to
publicly-trusted certificates (the write side of the `tls issue --acme`
contract — the same gate renewal's ACME leg keys on), and provisioning
must not hand out self-signed material. A client's single reqwest trust
configuration cannot verify self-signed and publicly-trusted targets at
once (`tls_certs_only` disables platform roots), so wiring one new
service self-signed would cut it off from every already-flipped client,
and a freshly written `ca_cert` client block would break that client
against the rest of the fleet:

1. **Certs** — without `acme.json`: create the CA if absent; issue a cert
   for each installed service whose `<svc>.pem`/`<svc>-key.pem` pair is
   missing. Existing material is never touched. With `acme.json`: nothing
   is issued — every service serves the shared wildcard pair, which is
   `tls issue --acme`'s (and renewal's) to mint, never `--fix`'s.
2. **Credential** — reuse `pki/credential` if present, else mint and write
   it. A service installed after the first `--fix` run is wired with the
   *same* credential on the next run. Auth is orthogonal to the trust
   model, so this step is identical on both kinds of install.
3. **Config writes** — where a service's `server.tls` is absent, write the
   block pointing at the issued pair — on an ACME install, at the shared
   `pki/acme-cert.pem`/`acme-key.pem` wildcard pair instead, and only
   while both halves exist: `--fix` never wires paths that are not there,
   and a missing wildcard pair is renewal's recovery territory, so
   `tls.absent` stays suggestion-only pointing at `doctor tls renew`
   until the pair lands. Where `server.auth` is absent, write
   `observatory` + the hash. Client blocks that are absent get the
   plaintext + CA path — except on an ACME install, where they get the
   plaintext and **no** `ca_cert`: the targets are publicly trusted and a
   `ca_cert` would disable the platform roots the client needs. The
   client set is the `CLIENT_WIRING` table (`provision/mod.rs`):
   sentinel / session-runner / calibrator-flats / focus-model /
   guide-darks / exposure-model / pier-cam / polar-align carry the pair top-level,
   planetarium-bridge nests it
   under its `rp` block (`/rp/service_auth`, `/rp/ca_cert` — planned
   only while that parent object exists, since fix ops never create
   intermediate structure),
   and rp and the guider are CA-only. **Present blocks are never overwritten** — a
   hand-set credential or hand-placed cert path is operator intent;
   incoherence surfaces as `auth.mismatch`/`tls.paths`,
   suggestion-only.
   **A missing config file has nothing to write into** — `tls.absent` /
   `auth.absent`'s `FileAbsent` case (§TLS and auth) plans no fix,
   so `--fix` silently does nothing for that service; the diagnosis is the
   whole of what doctor can offer until the file exists.

The same "absent means off" contract (§TLS and auth) is what makes this
safe: packages start services before any doctor run, and BDD/ConformU
configs that omit `tls`/`auth` keep meaning plain HTTP. After one `--fix`,
every wired service is TLS-on and auth-on, and services pick both up at
their next restart (the existing `--fix` restart advice covers it).

### Subcommands

- **`doctor tls issue`** — the cert step alone (CA-if-absent + missing
  service certs), without touching configs. `--services <name>...`
  restricts to named services; `--extra-san <host-or-ip>...` adds SANs —
  a value that parses as an address becomes an **IP SAN**, which is
  what a client dialing the service by LAN IP verifies against, and
  renewal preserves both kinds; `--force` re-issues service certs from
  the existing CA (never the CA itself). The service set defaults to the
  installed set, derived from the catalog.
- **`doctor tls issue --acme --domain <d> --dns-provider <p>
  (--dns-token <t> | --dns-token-var <NAME>) --email <e> [--staging]
  [--directory-url <u>] [--acme-root <pem>]
  [--dns-propagation-seconds <n>]`** — the ACME path (DNS-01, wildcard
  cert, account state persisted to `acme.json`). Publicly-trusted certs
  need no CA distribution to clients. The DNS credential takes one of two
  forms, and the form is what persists into `acme.json`: `--dns-token-var
  NAME` stores the indirection `$NAME` — the token itself never reaches
  disk, and issuance and renewal resolve it from the environment (renewal
  falling back to `renew.env`) — while `--dns-token` stores its value
  verbatim. A `--dns-token` value that does not start with `$` is a literal
  secret about to be persisted, usually because the shell expanded an
  unquoted `$VAR` before doctor saw it — and a literal in `acme.json` also
  means `renew.env` is never consulted, so a rotated token silently stops
  taking effect; doctor warns loudly on stderr and proceeds (a deliberate
  literal is legal). The two flags conflict; one is required with `--acme`.
  With the Cloudflare provider, `--domain` must sit at least one label
  **below** its zone apex — `rig.example.com` in the `example.com` zone,
  giving `<service>.rig.example.com` names: the enclosing zone is found by
  walking parent labels, and the apex itself is rejected because `*.<zone>`
  would also cover every sibling hostname in the zone. `--directory-url`
  overrides the Let's Encrypt endpoint entirely (an internal ACME CA such as
  step-ca — or Pebble in tests); `--acme-root` adds a PEM trust anchor for
  the ACME server's own TLS endpoint, which such private directories need;
  `--dns-propagation-seconds` tunes the wait between writing the TXT record
  and telling the server to validate (default 15). All three persist into
  `acme.json` — renewal must replay them unattended. Every signed ACME
  request retries a server-rejected anti-replay nonce (RFC 8555 §6.5) at two
  levels — per HTTP request inside instant-acme, plus a per-operation layer
  in doctor — because the fresh nonce a rejection carries can itself be
  rejected: Let's Encrypt does this when a request lands on a frontend with
  a diverged nonce pool, and Pebble injects it deliberately (5% of valid
  nonces by default), which the BDD suite inherits as a live exercise of the
  retry path.
- **`doctor tls flip-to-acme`** — the self-signed → ACME transition in
  one command; §The flip orchestrator below.
- **`doctor auth rotate`** — mint + distribute, as above.
- **`doctor auth hash-password [--stdin]`** — hash one password for
  hand-written configs (the third-party-driver escape hatch); prompt with
  confirmation, or read stdin.
- **`doctor tls renew [--force]`** — one-shot renewal for a platform
  scheduler; §Renewal below.

Subcommands report through the same report schema (`--json` works on all
of them); provisioning actions appear in `fixes_applied` as non-pointer
operations (`generate-ca`, `generate-cert`, `mint-credential`,
`renew-acme`) next to the config-pointer ops, which the
permissive parse lets older consumers skip.

### The flip orchestrator — `doctor tls flip-to-acme`

```
doctor tls flip-to-acme [--domain <d> --dns-provider <p>
                         (--dns-token <t> | --dns-token-var <NAME>) --email <e>
                         [--staging] [--directory-url <u>] [--acme-root <pem>]
                         [--dns-propagation-seconds <n>]]
                        [--dry-run] [--allow-staging]
```

The ACME convergence checks make the flip a two-command recipe
(`tls issue --acme` + `--fix` + the reported hosts entries);
`flip-to-acme` wraps that sequence in one transaction. It shares
`tls issue --acme`'s issuance flags (`--dns-token-var` included, with the
same literal-token warning and either-flag-required rule) and runs four
stages:

1. **Preconditions** — each refusal is a named reason on stderr, exit 2,
   before anything is written:
   - Every unit-installed service must have a config file. A `FileAbsent`
     service has nothing to write the flip into (§What `--fix` adds), so
     the flip would "succeed" while silently leaving that service behind;
     the refusal names the services and the fix (start each once so it
     self-creates its config, or create an empty `{}`). Config-gated
     services are exempt, as everywhere `FileAbsent` is judged: an
     absent config is their normal disabled state — the unit cannot
     start without an operator-written file, so the flip leaves nothing
     behind, and enabling one later on the flipped install wires it to
     the wildcard pair directly (§What `--fix` adds).
   - A **staging** install never converges: `--staging`, or an
     existing `acme.json` declaring the staging endpoint, refuses unless
     `--allow-staging` is passed. The override exists for one purpose —
     rehearsing the *full* flip, issuance through convergence, on a
     disposable tree — and with it the run treats the staging install as
     convergeable: the convergence checks plan their fixes instead of
     downgrading to suggestion-only. Nothing else ever sets that mode; a
     plain `doctor --fix` on a staging install keeps withholding.
   - An explicit `--config-dir` must exist. The flip transitions an
     existing install; `tls issue` stays the one entry point that
     materializes a tree from nothing.
2. **Issuance, or accept the existing pair** — with no `acme.json`, the
   issuance flags are required and the ACME order runs exactly as
   `tls issue --acme` (same `acme.json`-before-order contract, same
   nonce retries). With `acme.json` and the wildcard pair both present,
   the pair is accepted and no order runs — which is what makes a re-run
   after a partial flip converge without spending a rate-limited ACME
   order; a `--domain` that contradicts `acme.json`'s refuses rather
   than guessing which domain the operator means. With `acme.json` but
   no wildcard pair the flip refuses, pointing at `doctor tls renew` —
   the documented recovery path, which replays the persisted settings.
3. **The op plan, staged in memory** — the plan is the convergence
   checks' own fixes (`tls.stale-selfsigned-pointer`, `tls.stale-ca-pin`,
   `sentinel.probe-domain`, `server.advertised-url`, and the
   `joins.client-transport`/`joins.client-auth` rewrites), iterated the
   same way the `--fix` fixpoint iterates — the host rewrite is only
   plannable once the target's `server.tls` points at the wildcard — but
   against **staged in-memory copies** of the configs instead of written
   rounds: every affected config is read once, each round's ops are
   applied to the staged values, and re-planning reads those values. A
   planning failure therefore costs zero **config** writes (ACME
   material an issuance leg already wrote — `acme.json`, the wildcard
   pair — is on disk and stays valid, renewal's territory as ever).
   Planning refuses that way, exit 2, in two more cases:
   - **An op writes a pointer back to a value it already held** in this
     plan — a removed pin set again, `A → B → A`. That is two checks
     disagreeing: re-planning would cycle until the round cap and the
     last round's op would win, so the refusal names the pointer and
     both checks' ops as a doctor defect. A forward chain such as a
     scheme rewrite followed by the host rewrite on the same URL is not
     a cycle.
   - **The staged end state leaves a service some client dials** (any
     target of the client-target registry) **on TLS material other than
     the wildcard pair**, judged by `joins.client-transport`'s
     certificate classifier. On the flipped install a client trusts the
     platform roots, and a CA pin would cut it off from every service on
     the wildcard, so no client-side value reaches such a service. The
     flip repoints only doctor's own per-service pair
     (`tls.stale-selfsigned-pointer`); hand-placed material — a copy of
     another service's pair included — is the operator's, so the refusal
     names each such service, its `server.tls` cert and key, and the
     clients that dial it, and the operator repoints it before
     re-running.

   Only then are the
   changed files written, one `rusty_photon_config::save` each (owner
   and mode preserved, as every fix write). POSIX offers no multi-file
   atomicity, so an unwritable file mid-sequence still leaves the
   earlier files rewritten: the error names exactly which files were and
   were not written, and re-running the command — or plain
   `doctor --fix`, whose convergence checks judge any partly flipped
   install — converges the remainder.
4. **Verification and the hosts block** — the flip families are
   re-diagnosed from disk and `dns.unresolvable` runs (report-only:
   the suggestion carries the exact loopback hosts line to paste, and on
   a staged facts file its `dns` object drives the judgment as usual).
   The report renders through the standard schema, `fixes_applied`
   carrying what was written; exit codes follow the CLI contract, so a
   flip that converged but whose public names do not resolve yet exits 1
   with the hosts line as the remaining step, and a converged, resolving
   install exits 0.

`--dry-run` runs stages 1 and 3–4 and writes nothing: the full
cross-round op plan is printed (and carried in the report's `plan`
field under `--json`), the verification reports the *current* state,
and the exit code grades that state like any other run — a converged
install plans zero ops and exits 0, which is the on-rig validation. A
planning refusal (stage 3) refuses a dry run the same way, exit 2, so
the validation names what the real run would refuse. An
install that still needs issuance reports that the ACME order would run
first and plans nothing (the plan is derived from the issued state, and
a dry run never orders — nor writes `acme.json`); under `--json` that
pending issuance is carried as a single `tls.flip-issuance-pending`
`warn` check, so stdout stays a report for machine consumers on every
path.

The flip deliberately plans **only** the transition. General repair —
absent `tls`/`auth` blocks, port collisions, retired keys — stays
`doctor --fix`'s job; on an ACME install its provisioning pass already
wires new services onto the wildcard pair. Rollback is manual and
config-pointer-only: the flip deletes no self-signed material.

### Renewal — `doctor tls renew` (D6b)

Renewal is a **one-shot command on a platform scheduler** (systemd timer /
Windows scheduled task / launchd interval — certbot's shape), not a
background task in any service: renewing zwo-camera's
cert must not require rp — or anything else — to be running. The command
is a no-op unless material is inside its renewal window, so one daily
timer serves self-signed installs (10-year certs: effectively never) and
ACME installs (90→45-day certs: roughly every other month) alike. Two
legs, both scoped to the resolved config root:

1. **Self-signed** — every `<svc>.pem`/`<svc>-key.pem` pair in the pki
   tree whose `not_after` is within 30 days is re-issued from the existing
   CA, **preserving the old cert's SANs** (unioned with the current
   hostname defaults, so `--extra-san` names given at issue time survive a
   renewal that no longer knows the flag). A pair whose key half cannot be
   loaded — unreadable, unparseable, or no longer matching the
   certificate's public key — is due regardless of the window: it cannot
   serve TLS now, however far off expiry is. The CA itself is never
   regenerated — a CA inside its window gets a loud warning naming the
   explicit operator act (delete `ca.pem` and `ca-key.pem`, then
   `doctor tls issue --force` so every service pair is re-issued from
   the new CA, and redistribute the anchor).
2. **ACME** — runs only when `<config-root>/acme.json` exists (the read
   side of the `tls issue --acme` contract: the file is written before the
   first order is attempted, so renewal — not a hand-replayed `issue`
   with every flag re-passed — is also the **recovery path** when that
   first order failed). A missing `acme-cert.pem` therefore counts as
   "due", as does one within `renewal_days_before_expiry` — and, as on
   the self-signed leg, a wildcard pair whose key half is missing or
   cannot be loaded. The order
   replays the persisted settings (directory URL, DNS provider and
   credentials — `$VAR` indirection resolves here, at 3am, which is why
   the env-var form matters; propagation wait; ACME trust root), retries
   a failed order up to 3 times (a new order each attempt — a failed
   DNS-01 authorization is dead), and rewrites the wildcard pair via
   write-then-rename so a service reloading mid-renewal never reads a
   torn file.

**`renew.env`: sourcing `$VAR` credentials on an unattended run.** A
platform scheduler starts `doctor tls renew` with no inherited shell
environment, so `$CLOUDFLARE_API_TOKEN` (or any other `$VAR`-indirected
`dns_credentials` value) has nowhere to resolve from at 3am unless
something puts it there first. Rather than three platform-specific
mechanisms (systemd `EnvironmentFile=`, a launchd `EnvironmentVariables`
plist key, a Windows machine-level env var), the renewal leg itself
parses `<config-root>/renew.env` — `KEY=VALUE` per line, blank lines and
whole-line `#` comments ignored (no inline comments: a trailing `#
note` becomes part of the value) — and consults it as a fallback when
resolving credentials, only for a `$VAR` name the process environment
doesn't already have (the process environment always wins). `renew.env`
is parsed into a map rather than injected with `std::env::set_var`,
since the renewal leg runs on a multi-thread Tokio runtime where
mutating the process environment races any concurrent read. The file
is optional
(a self-signed-only install, or one with literal, non-`$` credentials,
never needs it) and sits beside `acme.json`, so it gets the same
ownership alignment (`align_pki_ownership`) after a root-run renewal.
Create it 0600 and owned by the service user (`rusty-photon` on Linux,
the brew-services user on macOS):

```
CLOUDFLARE_API_TOKEN=xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx
```

This is the same mechanism on all three platforms — no unit, plist, or
Scheduled Task edits needed to make `$VAR` indirection work.

After a successful ACME renewal, `post_renewal_hooks` from `acme.json`
run in order (`sh -c` / `cmd /C`) — the place to distribute a renewed
certificate to other machines. Every hook runs even if an earlier one
fails; any failure exits 2, because a silently-failed hook means a remote
machine keeps its old cert until it expires — exactly the unattended
night-time failure this command exists to prevent. A hook runs with no
stdin, no terminal (one that would prompt — `ssh` for a passphrase, `sudo`
for a password — fails at once instead of waiting), and its stdout discarded
(doctor's own stdout carries the report; a hook's can carry key material),
its stderr's tail kept for the failure message, and under a 5-minute
deadline: above the ~2 minutes an `scp` to an unreachable host takes for TCP
to give up. A hook still running then is stopped, with anything it started,
and counts as failed — and the hooks after it still run, because one
unreachable machine must not cost the others their certificates. Exit 0
means "nothing was due" or "everything due was renewed"; the timer unit
needs no logic. `--force` ignores the windows and renews everything both
legs own (self-signed pairs re-issue; the ACME order runs) — the manual
escape hatch and the test affordance.

**The swap is in-process**: `rusty-photon-tls`'s
acceptor serves through a `ReloadableCertResolver` — on a TLS handshake,
at most once every 60 s, it re-stats the configured cert/key files and
reloads the pair when an mtime changed. A pair that fails to load or
whose key does not match its cert (the torn-write window, closed
belt-and-suspenders by rustls' `keys_match`) is skipped with a `debug!`
log and the old cert keeps serving until the next check. No signals, no
watcher lifecycle, no new dependencies, portable to all three platforms
— and no restart, so renewal can never interrupt an exposure. Services
need no code or config change: the resolver is inside
`build_tls_acceptor`. Auth rotation is restart-based (§The observatory
credential).
Because the trigger is the files' **mtime**, a `post_renewal_hooks`
command that distributes certs to another machine must not preserve
timestamps — `scp -p` or `rsync -a`/`-t` land a renewed pair the remote
services never notice until restart; plain `scp`/`cp` update the mtime
and hot-reload works.

**Timer units** (shipped in sentinel's package — it carries the doctor
binary and these units):

- systemd: `services/sentinel/pkg/rusty-photon-renew.service`
  (`Type=oneshot`, `ExecStart=/usr/bin/rusty-photon-doctor tls renew`,
  `User=rusty-photon`, no `[Install]` — static, timer-armed)
  + `rusty-photon-renew.timer` (`OnCalendar=daily`,
  `RandomizedDelaySec=1h`, `Persistent=true` — a powered-off-by-day
  observatory machine still renews on next boot). The deb enables and
  starts the timer on install; the rpm enables it (Fedora convention —
  it arms on the next boot, or `systemctl start rusty-photon-renew.timer`
  once by hand). Both packagers enable on the timer's **first
  appearance** — a fresh install or the upgrade that first ships it —
  and preserve an operator's explicit disable on later upgrades. Sentinel's service discovery deliberately skips the
  `renew` unit: it is a job, not a daemon — supervising it would
  restart-loop a failed 3am run. Nothing watches it, in other words, which
  is why a failed run is `units.failed`'s to report: the unit stays
  `failed` after a bad night, and certificates simply stop renewing until
  someone looks.
- Windows: the MSI registers a Scheduled Task `rusty-photon-renew`
  (daily, 03:00) running `rusty-photon-doctor.exe tls renew` as
  LocalSystem — the account the services already run as; uninstall
  removes it.
- macOS: sentinel's formula installs `rusty-photon-renew.plist`
  (`StartCalendarInterval` daily, 03:00) into its keg; a formula manages
  one brew service (the sentinel daemon), so the operator loads the
  plist once — `launchctl bootstrap gui/$UID <keg>/rusty-photon-renew.plist`
  (the formula's caveats print the exact command). It runs as the
  operator user brew services use.

**Ownership under sudo.** Provisioning and renewal end by aligning the
pki tree (and `acme.json`) with the config root's owner: a
`sudo rusty-photon-doctor --fix` on a packaged host creates fresh key
material root-owned — files with no original whose owner
`rusty_photon_config::save` could preserve — and without the alignment
the services could not read their keys and the renewal timer (which runs
as the service user) could not renew them. Unprivileged runs are a
no-op (every owner already matches).

An entry the sweep cannot hand over aborts loudly **only when it is
material something reads**: the pki directory itself (renewal writes new
pairs into it), any `*.pem`, `credential`, `acme-account.json`, plus
`acme.json` and `renew.env` beside the configs. A silently root-owned key
breaks TLS at the next service start, and that is worth exit 2. Every
other entry in the tree — `ca.srl`, the serial counter
`openssl x509 -req -CAcreateserial` leaves beside the CA whenever an
operator hand-mints a certificate for a third-party driver, a leftover
CSR, an editor's backup — is aligned best-effort and only warns. Doctor
neither writes nor reads those, and one of them landing root-owned must
not disable unattended renewal: the renewal unit runs as the service
user, which cannot chown a root-owned file, so a fatal sweep would fail
the timer every day, for good, with nothing but a `failed` unit nobody
watches to show for it (`units.failed` exists because that is invisible
otherwise). Because the sweep runs *after* both renewal legs, a failure
there is not a failed renewal — the message says so, and names the
material and the `chown` that repairs it, so a renewal that wrote a pair
is never mistaken for a failed ACME order.

## Report

One schema, shared by the text renderer, `--json`, and the per-service
`doctor` subcommands central doctor aggregates. Its canonical home is
`rusty-photon-doctor-checks` (central doctor re-exports it), because every
service binary serializes it. It versions and
parses **permissively** (`#[serde(default)]`, unknown fields tolerated,
unknown `status`/`mode`/`op` values degrade to explicit `Unknown`
variants) — the inverse of the config convention, so a doctor and a
service from different nightlies degrade to a partial report instead of
refusing to run. `mode` is `"service"` in a
per-service report; `doctor_version` always carries the **emitting**
binary's version, which is what makes version skew visible in an
aggregated report.

```json
{
  "schema_version": 1,
  "doctor_version": "0.1.0",
  "mode": "packaged",
  "config_dir": "/var/lib/rusty-photon/.config/rusty-photon",
  "checks": [
    {
      "name": "ports.collision",
      "service": "qhy-focuser",
      "status": "fail",
      "detail": "qhy-focuser and dsd-fp2 both resolve to port 11113 (qhy-focuser: configured; dsd-fp2: configured)",
      "suggestion": "set a distinct server.port in dsd-fp2.json (default 11119)",
      "fixes": [
        { "op": "set-number", "service": "dsd-fp2", "pointer": "/server/port", "value": 11119 }
      ]
    }
  ]
}
```

- `fixes` (per check, empty and omitted when none) carries the
  machine-applicable fix plan as primitive JSON-pointer operations —
  `set-number`, `set-string`, `set-object` (for whole
  `server.tls`/`server.auth`/client blocks), `remove-key` — against one
  service's config file. Primitive ops keep the schema forward-parseable:
  an aggregating doctor that does not recognize a newer op simply cannot
  apply it, and says so, instead of misparsing the check.
- `fixes_applied` (top level, populated by `--fix` runs) records what was
  actually written, one entry per applied fix: the originating check name
  and the operation (which carries the service). Like `fixes`, it is
  omitted when empty — a consumer must treat the missing field as an empty
  list, which the permissive parse does by construction. On a `--fix` run
  the `checks` array is the **post-fix** diagnosis — the exit code and the
  report describe the state the operator is left with.
- `plan` (top level, populated only by `tls flip-to-acme --dry-run`)
  carries the staged cross-round op plan in `fixes_applied`'s shape —
  what a real run would write, distinct from `fixes_applied` because
  nothing was. Omitted when empty, tolerated as an unknown field by
  older consumers — the same permissive contract as everything else.
- `absent` (per check, omitted when not set) marks a check whose verdict
  is a missing device: `{}` when the verdict is about the service's
  device, `{"device_type": "Camera", "device_number": 0}` when it is about
  one device. Central doctor reads it to look up the device's power
  (§Powered-off devices), and a check the reading turns `ok` keeps it.

`ok` checks are included (an empty report is indistinguishable from a doctor
that skipped everything); the text renderer summarizes them, prints
`warn`/`fail` in full, and lists applied fixes.

## CLI contract

```
doctor [--config-dir <path>] [--json] [--fix [--service <name>]...]
doctor tls issue [--acme --domain <d> --dns-provider <p>
                  (--dns-token <t> | --dns-token-var <NAME>) --email <e>
                  [--staging] [--directory-url <u>] [--acme-root <pem>] [--dns-propagation-seconds <n>]]
                 [--services <name>...] [--extra-san <host-or-ip>...] [--force]
doctor tls flip-to-acme [<the tls issue --acme flag set>] [--dry-run] [--allow-staging]
doctor tls renew [--force]
doctor auth rotate
doctor auth hash-password [--stdin]
```

- Default run (no subcommand) diagnoses and prints the human-readable
  report to stdout; it writes nothing. On a packaged host the diagnosis
  includes the per-service probes (§Aggregation); a dev checkout has no
  units to probe.
- `--fix` applies the machine-applicable fixes (see §Repair) and the
  provisioning pass (see §Provisioning), re-diagnoses, and reports the
  post-fix state.
- `--service <name>` limits what `--fix` writes to that service, and repeats
  (§One service at a time). It requires `--fix`.
- `--json` prints the report JSON instead, on every subcommand.
- `--config-dir` scopes subcommands too — the pki tree anchors at the
  resolved config root.
- `--platform-facts <file>` exists only under the `mock` feature (tests).
- Logging goes to stderr via `tracing` (`debug!` throughout; the report is
  the product, not the log).

The per-service subcommand (`rusty-photon-<svc> doctor [--config <file>]
[--json]`, §Per-service doctors) mirrors this contract: same output modes,
same exit codes, no flags beyond these.

Exit codes:

| Code | Meaning |
|---|---|
| 0 | Diagnosis ran; no `fail`-status checks (warnings allowed). After `--fix`: the post-fix state is clean. |
| 1 | Diagnosis ran; at least one check failed (after fixes, on a `--fix` run). |
| 2 | Doctor itself could not run (a usage error, an unresolvable config dir, a `--service` it cannot write, an inspector error, or a failed fix write). |

Scripts and CI can gate on "the rig is coherent" without parsing JSON.

## Configuration

Doctor has **no config file**. Its inputs are the flags above. This is
deliberate: a config-repair tool with its own config file would need a
doctor. (`acme.json` is provisioning *state* doctor writes and reads back —
account URL, domain, DNS provider, and the settings renewal replays
unattended — not configuration of doctor's own behavior.)

## Verification

- **Unit** — catalog parsing/uniqueness and the per-service `doctor.toml`
  parity tests (including serial pointer/defaults against each service's
  own config shape, and `usb_vendor` against each shipped udev rule);
  per-check tests against tempdir fixtures; the `doctor-checks` crate's pure
  predicates against staged facts, and its gatherer against fake root trees;
  report schema round-trip including a forward-compatibility case (unknown
  fields, unknown status/mode/op values from a newer binary); the shared
  service-doctor runner against a fake typed-load closure (typo'd key named,
  absent file ok, exit-code mapping). For client-target joins: scheme
  mismatch in both directions, the ACME-vs-self-signed CA-trust split
  (including rp's shared top-level `ca_cert`), absent-vs-wrong credential
  handling, rp's plate-solver/guider `joins.client-auth` fix-eligible path
  (writing the observatory credential to `plate_solver.auth` /
  `equipment.mount.guiding.auth`), each MCP client's URL of rp joined at
  its `CLIENT_WIRING` pointer with no `joins.client-auth` beside it, a
  non-loopback host resolving to
  nothing, and that the scheme- and host-rewrite helpers never introduce
  the trailing slash a URL-parser round trip would. For the ACME name join
  and host rewrite: the resolver joins exactly `<svc>.<domain>` for the
  port-matched service (a foreign name, nested subdomain, foreign domain, or
  absent/unreadable `acme.json` all keep the loopback-only shape), a
  loopback URL against an ACME target composes the scheme and host rewrites
  into one written value, a staging `acme.json` reports the break without a
  fix, and a monitor's discrete `host` field is rewritten in place. For the
  ACME convergence family: the stale-pointer check distinguishes doctor's
  per-service pair (fix), a hand-placed path (suggestion-only), the
  already-converged wildcard pointer (silent), and a missing wildcard pair
  (silent); the stale-pin check judges each `CLIENT_WIRING` pointer plus
  ui-htmx's per-target `ca_cert_path` and plans `remove-key` only for the
  doctor-written `pki/ca.pem` path; `probe_domain` and `advertised_url`
  fixes carry the derived values and respect present ones; the staging
  downgrade holds for every check in the family; and the DNS judgment is
  case-insensitive and driven by staged or gathered facts, with the resolver
  helper tested against deterministic names only. For powered-off
  devices: a roster device's join to a service and its device type, one
  output reading off for a device on two, the every-device rule for a
  check about the service, a device on no output, a check with no device
  on an output left as it is, the reading against a stub driver (off, on,
  an Alpaca error, a name no switch carries, an answer that does not
  parse), and `absent` on each verdict the reading covers and on no
  other.
- **BDD** (`services/doctor/tests`, built with the `mock` feature) — seed a
  scratch config dir and a platform-facts file with known-broken states (port
  collision, dangling watchdog service, sentinel's retired `services` map, unparseable JSON,
  missing `ConditionPathExists` target, absent polkit rule, a client target
  stale against a TLS/auth-provisioned peer), run the real binary, assert
  the diagnosis, the exit code, and the `--json` schema. For `--fix`:
  assert the rewritten file contents (untouched fields preserved),
  post-fix convergence, idempotence of a second run, that a default run
  writes nothing, and that unfixable checks stay reported without a write.
  For `--service`: the unnamed services' files stay byte-identical and get
  no certificate pair while their findings stay reported, a named client is
  wired to a target whose file does not change, a second run applies
  nothing, and each refusal leaves the tree as it was.
  For hardware: stage `hardware` facts (nodes, USB inventory, COM-port
  listing, groups, rule contents) and assert each check's fail/warn split
  against enabled and disabled units, that a USB scan or COM-port listing
  that could not run fails whatever the unit's state, plus that a facts
  file without a `hardware` object skips the family. For the ACME
  convergence checks (staged `acme.json` + wildcard pair): each fires on divergence, `--fix` converges a
  previously provisioned install onto the flip end state within the
  fixpoint loop (repointed `server.tls`, removed pins, written
  `probe_domain`/`advertised_url`, rewritten client URLs), a second
  `--fix` applies nothing, a staging `acme.json` downgrades to
  suggestion-only, hand-set material stays untouched, a removed pin
  stays removed while a dialed service serves hand-placed material
  (reported as that service's break), and staged `dns` facts drive the
  hosts-line report. For the flip orchestrator:
  `--dry-run` prints the cross-round op plan (host rewrites
  included) and writes nothing; each precondition refuses with its named
  reason (missing config file, staging without the override, `--domain`
  contradicting `acme.json`, missing pair pointing at `doctor tls
  renew`, absent `acme.json` without the issuance flags); a full flip
  against a staged self-signed tree converges to the same file end
  state `--fix` reaches; a re-run applies nothing; a plan leaving a
  dialed service on hand-placed material refuses by name, dry run
  included, with nothing written;
  `--allow-staging` converges a staging tree; and staged `dns` facts
  drive the final hosts-line verification and the exit code. For aggregation: staged unit facts point the shell-out at
  stub binaries (canned report, canned garbage, canned clap error for the
  skew case) and the HTTP probe at a stub management endpoint; assert the
  merge, the `service` attribution, and that a degraded probe warns
  instead of failing. For powered-off devices: staged hardware facts, an
  `rp` config with a power map and a stub power box. A device missing
  from the bus or its node whose output reads off is `ok`, one whose
  output reads on or whose box does not answer keeps its verdict, a stub
  per-service doctor's check that carries `absent` and an active
  service's placeholder are judged the same way, and a rig whose devices
  are present sends the box nothing.
- **Per-service BDD** — the subcommand itself follows the smoke-suite
  convention of `bdd-infra`'s tls-auth smoke: one scenario per service asserting
  `doctor --json` exits 0 on a valid config and exits 1 naming the key on
  a typo'd one, with the deep behavior (rendering, absent-file, SDK
  enumeration against the sim/mock backends) covered once in
  representatives and the shared runner's unit tests.
- **On-host** (all three platforms) — the real inspectors validated
  against a packaged Linux host, the Windows VM (SCM), and macOS (brew
  services). The D4 gatherer gets the same three legs, plus
  the rig's unplug-proof: disconnect a device, run doctor, confirm the
  report is honest.
- **D6a** — unit: the cert/ACME module tests; credential
  mint → Argon2id hash → verify round-trip; pki paths anchor at the
  resolved config root. BDD: against a scratch `--config-dir`, `--fix`
  creates the CA/certs/credential and writes `tls`/`auth` + client blocks
  (hash server-side, plaintext client-side); a second run applies nothing
  and reuses the credential for a newly-appearing service; hand-set blocks
  survive untouched; `auth.mismatch` fires on an incoherent pair;
  `doctor tls issue --force` re-issues service certs but never the CA;
  `doctor auth rotate` re-aligns a mismatched pair. ACME-aware
  provisioning: with a staged `acme.json` and wildcard pair, `--fix` wires
  a new service's `server.tls` to the pair (no CA, no per-service pair is
  created) and writes client blocks carrying the credential but no
  `ca_cert`; with `acme.json` but no wildcard pair, `tls.absent` stays
  suggestion-only pointing at `doctor tls renew` and no self-signed
  material appears. `tls_issue.feature` and `acme_setup.feature` cover
  the issuance commands, and `bdd-infra`'s `run_once` tests run them as
  one-shot binaries. On-host: a packaged install goes TLS-on/auth-on with
  one `--fix` and every service answers authenticated HTTPS after restart.
- **D6b** — unit: `not_after` parsing and window arithmetic against
  world-generated short-lived certs; SAN preservation across a re-issue;
  order retry against a `MockAcmeClient` that fails then succeeds; the
  resolver's reload/throttle/torn-pair mechanics against real files, plus
  one full handshake proving a swapped pair is served without rebinding.
  BDD (self-signed leg, no network): a pki tree staged with
  near-expiry/expired pairs → `renew` re-issues exactly those, preserves
  SANs, never touches the CA, and a fresh tree is a no-op with exit 0;
  `tls.expiry` fails on an expired configured cert and warns inside the
  window. BDD (ACME leg, `@pebble`): end-to-end against
  [Pebble](https://github.com/letsencrypt/pebble) — Let's Encrypt's ACME
  test server — plus its `pebble-challtestsrv` DNS sidecar: `tls issue
  --acme --directory-url` obtains a real wildcard cert through the real
  `instant-acme` order flow, which the `MockAcmeClient` unit tests cannot
  reach; `renew` no-ops outside the window, renews a short-validity cert
  inside it, runs `post_renewal_hooks`, and exits 2 on a failing hook.
  The `@pebble` scenarios need `PEBBLE_PATH` + `PEBBLE_CHALLTESTSRV_PATH`
  (CI provisions both via `.github/actions/install-pebble`; locally the
  suite announces loudly when it skips them — see
  `docs/skills/testing.md`).

## MVP scope

Doctor diagnoses an install's configs, service manager and device surface
(D2, D4), repairs what is derivable (D3), aggregates the per-service
doctors (D5), provisions TLS and the observatory credential (D6a), renews
certificates (D6b), joins every client address against the service it
targets, and converges a self-signed install onto ACME. Nothing in that
scope is deferred.
