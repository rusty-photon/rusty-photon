//! The D2 check set (docs/services/doctor.md §Diagnosis).
//!
//! Every check is a pure function over the scanned configs and the gathered
//! platform facts — no network, no writes. Check names are the stable
//! identifiers the report schema carries.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::catalog::{self, CatalogEntry};
use crate::facts::{DnsFacts, Platform, PlatformFacts};
use crate::provision::acme_config::AcmeConfig;
use crate::report::{Check, Mode};
use crate::scan::{
    self, unknown_config_files, ClientAuthView, RpView, SentinelView, ServerBlock, ServiceScan,
    UiHtmxView,
};
use rusty_photon_server_config::doctor_toml::ServerClass;

/// Everything the checks look at.
pub struct Context {
    pub config_dir: PathBuf,
    pub facts: PlatformFacts,
    pub mode: Mode,
    pub scans: Vec<ServiceScan>,
    /// Device-surface facts: staged by the test seam, gathered from the
    /// host on a real run, `None` when a staged scenario has no hardware
    /// story (the family is then skipped — never probed under a mock).
    pub hardware: Option<rusty_photon_doctor_checks::HardwareFacts>,
    /// Deliberately treat a staging `acme.json` as convergeable — set
    /// only by `tls flip-to-acme --allow-staging`'s own contexts
    /// (docs/services/doctor.md §The flip orchestrator); every other
    /// entry point withholds the convergence fixes on a staging install.
    pub converge_staging: bool,
}

impl Context {
    /// Scan the config dir and derive the mode from the unit inventory.
    ///
    /// DNS resolvability is deliberately *not* gathered here, unlike the
    /// hardware facts: `dns.unresolvable` runs only on the final report
    /// ([`dns_resolution`], appended beside the aggregation probes), so a
    /// slow or misconfigured resolver never multiplies its timeouts
    /// across the `--fix` fixpoint rounds — staged `facts.dns` rides
    /// along untouched.
    #[must_use]
    pub fn gather(config_dir: PathBuf, mut facts: PlatformFacts) -> Self {
        let mode = if facts.units.is_empty() {
            Mode::ConfigOnly
        } else {
            Mode::Packaged
        };
        let scans: Vec<ServiceScan> = catalog::catalog()
            .iter()
            .map(|entry| scan::scan_service(&config_dir, entry))
            .collect();
        let hardware = facts.hardware.take().or_else(|| {
            facts.probe_hardware.then(|| {
                rusty_photon_doctor_checks::gather(&crate::hardware::probe_request(&scans, &facts))
            })
        });
        Self {
            config_dir,
            facts,
            mode,
            scans,
            hardware,
            converge_staging: false,
        }
    }

    /// [`Context::gather`], with `staged` values standing in for the
    /// services they name — the flip orchestrator's planning rounds
    /// re-diagnose the configs its staged ops mutated without a single
    /// write (docs/services/doctor.md §The flip orchestrator). Services
    /// absent from `staged` are read from disk as usual; the flip
    /// families never consult hardware, so nothing is probed.
    #[must_use]
    pub fn gather_staged(
        config_dir: PathBuf,
        facts: PlatformFacts,
        staged: &BTreeMap<String, serde_json::Value>,
    ) -> Self {
        let mut facts = facts;
        facts.hardware = None;
        facts.probe_hardware = false;
        let mut ctx = Self::gather(config_dir, facts);
        for scan in &mut ctx.scans {
            if let Some(value) = staged.get(scan.entry.name) {
                *scan = scan::scan_service_from_value(&ctx.config_dir, scan.entry, value.clone());
            }
        }
        ctx
    }

    /// Unit-installed services whose config file does not exist — the
    /// flip precondition's subjects: a `FileAbsent` service has nothing
    /// for the flip to write into.
    ///
    /// Config-gated services are exempt, mirroring `tls_auth_file_absent`:
    /// an absent config is their normal disabled state ("start it once"
    /// does nothing — the unit cannot start at all without an
    /// operator-written file), so the flip leaves nothing behind, and
    /// when the operator later enables one on the flipped install the
    /// ACME-aware provisioning pass wires it to the wildcard pair
    /// directly.
    #[must_use]
    pub fn installed_without_config(&self) -> Vec<String> {
        self.scans
            .iter()
            .filter(|s| self.installed(s.entry) && !s.config_present() && !s.entry.config_gated)
            .map(|s| s.entry.name.to_string())
            .collect()
    }

    fn scan(&self, name: &str) -> Option<&ServiceScan> {
        self.scans.iter().find(|s| s.entry.name == name)
    }

    /// A service takes part in diagnosis when its unit is installed or its
    /// config file exists.
    fn participates(&self, scan: &ServiceScan) -> bool {
        scan.config_present() || self.installed(scan.entry)
    }

    /// The participating service names — the "installed set" the
    /// provisioning pass and `doctor tls issue` issue certificates for.
    #[must_use]
    pub fn installed_services(&self) -> Vec<String> {
        self.scans
            .iter()
            .filter(|s| self.participates(s))
            .map(|s| s.entry.name.to_string())
            .collect()
    }

    /// The services whose config file exists and is valid JSON: the files
    /// a rotation rewrites. An installed service without one (a
    /// config-gated service the operator has not configured, or one never
    /// started) has no `server.auth` to rotate; the provisioning pass
    /// writes the current credential into its config once there is one. A
    /// file that exists but cannot be used never gets this far: rotate
    /// refuses first ([`Self::unusable_configs`]).
    #[must_use]
    pub fn configured_services(&self) -> Vec<String> {
        self.scans
            .iter()
            .filter(|s| s.value().is_some())
            .map(|s| s.entry.name.to_string())
            .collect()
    }

    /// Why `--fix --service` cannot write each of `names`' config files:
    /// no service of that name exists, or it has no file. Empty when every
    /// one has a file. A file that exists but cannot be used is no refusal
    /// here: the read-level checks report it, and nothing is planned for it.
    #[must_use]
    pub fn unwritable_services(&self, names: &[String]) -> Vec<String> {
        names
            .iter()
            .filter_map(|name| match self.scan(name) {
                None => Some(format!("no service is named {name}")),
                Some(scan) if !scan.config_present() => Some(format!(
                    "{name} has no config file ({} does not exist)",
                    scan.config_path.display()
                )),
                Some(_) => None,
            })
            .collect()
    }

    /// The config files that exist but cannot be used, each with why: one
    /// that cannot be read, is not valid JSON, or has a `server` block its
    /// service refuses (`config.unreadable`, `config.json-syntax`,
    /// `config.server-shape`). A rotation refuses while there is one: that
    /// service and the clients aimed at it would end on different
    /// credentials, since the client half resolves no target to it.
    #[must_use]
    pub fn unusable_configs(&self) -> Vec<(PathBuf, String)> {
        self.scans
            .iter()
            .filter_map(|s| {
                let why = match (&s.raw, &s.server) {
                    (Some(Err(scan::ReadError::Unreadable(e))), _) => {
                        format!("cannot be read: {e}")
                    }
                    (Some(Err(scan::ReadError::InvalidJson(e))), _) => {
                        format!("is not valid JSON: {e}")
                    }
                    (_, ServerBlock::Invalid(e)) => {
                        format!("has a server block its service refuses: {e}")
                    }
                    _ => return None,
                };
                Some((s.config_path.clone(), why))
            })
            .collect()
    }

    fn installed(&self, entry: &CatalogEntry) -> bool {
        self.facts.unit(&entry.unit_name()).is_some()
    }
}

/// Run every check.
#[must_use]
pub fn run_all(ctx: &Context) -> Vec<Check> {
    let mut checks = Vec::new();
    checks.extend(inventory(ctx));
    checks.extend(config_parsing(ctx));
    checks.extend(ports(ctx));
    checks.extend(units_and_privileges(ctx));
    checks.extend(failed_units(ctx));
    checks.extend(name_joins(ctx));
    checks.extend(url_conventions(ctx));
    checks.extend(tls_and_auth(ctx));
    checks.extend(pki_ownership(ctx));
    checks.extend(client_target_joins(ctx));
    checks.extend(fake_mount_join(ctx));
    checks.extend(pier_cam_shared_join(ctx));
    checks.extend(acme_convergence(ctx));
    checks.extend(rp_platform_defaults(ctx));
    checks.extend(rp_retired_orchestrator_surface(ctx));
    checks.extend(crate::hardware::checks(ctx));
    checks
}

fn svc(scan: &ServiceScan) -> String {
    scan.entry.name.to_string()
}

// ---- Inventory (packaged mode only) ----

fn inventory(ctx: &Context) -> Vec<Check> {
    if ctx.mode != Mode::Packaged {
        return Vec::new();
    }
    let mut checks = Vec::new();
    for scan in &ctx.scans {
        let installed = ctx.installed(scan.entry);
        match (installed, scan.config_present()) {
            (true, false) => {
                // A config-gated service (docs/packaging.md) hard-requires a
                // hand-written config — "start it once" would do nothing.
                // `condition_path` is the Linux/systemd fact naming the exact
                // gate file; Windows (the service stops itself without its
                // config) and macOS carry no equivalent fact, so
                // `scan.entry.config_gated` is the portable signal every
                // platform can fall back to.
                let systemd_gate = ctx
                    .facts
                    .unit(&scan.entry.unit_name())
                    .and_then(|u| u.condition_path.as_ref());
                let (detail, suggestion) = match systemd_gate {
                    Some(gate) => (
                        format!(
                            "unit {} is installed but {} does not exist — this \
                             service requires a hand-written config (the unit is \
                             gated on {}) and cannot start without one",
                            scan.entry.unit_name(),
                            scan.config_path.display(),
                            gate.display()
                        ),
                        format!(
                            "this service needs a hand-written config — the unit is \
                             gated on {} — so create that file, then start the unit",
                            gate.display()
                        ),
                    ),
                    None if scan.entry.config_gated => (
                        format!(
                            "unit {} is installed but {} does not exist — this \
                             service has no sensible default config and cannot \
                             start without one",
                            scan.entry.unit_name(),
                            scan.config_path.display()
                        ),
                        format!(
                            "this service has no sensible default — create {} by hand, \
                             then start the unit",
                            scan.config_path.display()
                        ),
                    ),
                    None => (
                        format!(
                            "unit {} is installed but {} does not exist — the service \
                             has never started, or writes its config somewhere \
                             unexpected",
                            scan.entry.unit_name(),
                            scan.config_path.display()
                        ),
                        format!(
                            "start it once so it self-creates its defaults: e.g. `{}`",
                            start_command(ctx.facts.platform, &manager_name(ctx, scan.entry))
                        ),
                    ),
                };
                checks.push(Check::warn(
                    "inventory.unit-without-config",
                    Some(svc(scan)),
                    detail,
                    Some(suggestion),
                ));
            }
            (false, true) => checks.push(Check::warn(
                "inventory.config-without-unit",
                Some(svc(scan)),
                format!(
                    "{} exists but no {} unit is installed — a leftover from a \
                     removed package, or a hand-copied stray",
                    scan.config_path.display(),
                    scan.entry.unit_name()
                ),
                None,
            )),
            (true, true) => checks.push(Check::ok(
                "inventory.unit-and-config",
                Some(svc(scan)),
                format!("unit installed and {} present", scan.config_path.display()),
            )),
            (false, false) => {}
        }
    }
    // A service's state file is its own, not a misnamed config: the
    // remedy below would destroy the state it holds.
    let known: Vec<String> = catalog::catalog()
        .iter()
        .flat_map(|entry| std::iter::once(entry.config_file()).chain(entry.state_file.clone()))
        .collect();
    for name in unknown_config_files(&ctx.config_dir, &known) {
        checks.push(Check::warn(
            "inventory.unknown-config",
            None,
            format!(
                "{name} in {} matches no packaged service — no service will ever \
                 read it",
                ctx.config_dir.display()
            ),
            Some("rename it to a service's <svc>.json, or remove it".to_string()),
        ));
    }
    checks
}

/// The name the service manager itself knows the unit by — the brew
/// nightly channel's formula name when that is what is installed, else the
/// unit stem. Remediation text must name what the operator can type.
fn manager_name(ctx: &Context, entry: &CatalogEntry) -> String {
    ctx.facts
        .unit(&entry.unit_name())
        .and_then(|u| u.source_name.clone())
        .unwrap_or_else(|| entry.unit_name())
}

/// The platform's way to start a service once, for suggestion text.
fn start_command(platform: Platform, unit: &str) -> String {
    match platform {
        Platform::Linux => format!("systemctl start {unit}"),
        Platform::Windows => format!("Start-Service {unit}"),
        Platform::Macos => format!("brew services start {unit}"),
    }
}

// ---- Config parsing ----

fn config_parsing(ctx: &Context) -> Vec<Check> {
    let mut checks = Vec::new();
    for scan in ctx.scans.iter().filter(|s| ctx.participates(s)) {
        match &scan.raw {
            None => continue,
            Some(Err(scan::ReadError::InvalidJson(e))) => {
                checks.push(Check::fail(
                    "config.json-syntax",
                    Some(svc(scan)),
                    format!(
                        "{} is not valid JSON ({e}) — the service will refuse to \
                         start rather than silently reset it",
                        scan.config_path.display()
                    ),
                    Some("fix the JSON by hand; every field is preserved on disk".to_string()),
                ));
                continue;
            }
            Some(Err(scan::ReadError::Unreadable(e))) => {
                checks.push(Check::fail(
                    "config.unreadable",
                    Some(svc(scan)),
                    format!("{} could not be read: {e}", scan.config_path.display()),
                    Some(
                        "fix the file's permissions or ownership — the service user \
                         must be able to read and rewrite it"
                            .to_string(),
                    ),
                ));
                continue;
            }
            Some(Ok(_)) => {}
        }
        match &scan.server {
            ServerBlock::Invalid(e) => {
                checks.push(Check::fail(
                    "config.server-shape",
                    Some(svc(scan)),
                    format!(
                        "the server block in {} does not parse ({e}) — the service \
                         will refuse to start",
                        scan.config_path.display()
                    ),
                    None,
                ));
                // Every check that reads `server.tls` / `server.auth` needs a
                // parsed block and self-limits without one. Silence there
                // would read as a clean bill of health for the one service
                // whose config doctor understands least, so the cost is
                // stated rather than left to be inferred from absent rows.
                checks.push(Check::warn(
                    "config.checks-skipped",
                    Some(svc(scan)),
                    format!(
                        "{} was not diagnosed for TLS or auth — tls.absent, \
                         auth.absent, tls.paths, tls.expiry, tls.auth-without-tls, \
                         auth.mismatch, every client-target join that resolves \
                         here and (on an ACME install) tls.stale-selfsigned-pointer \
                         and server.advertised-url need a parsed server block",
                        scan.entry.name
                    ),
                    Some(
                        "fix the server block (config.server-shape names the error) \
                         and re-run; `doctor --fix` will not provision into a block \
                         it cannot parse"
                            .to_string(),
                    ),
                ));
            }
            ServerBlock::Parsed { .. } | ServerBlock::BlockAbsent => checks.push(Check::ok(
                "config.server-shape",
                Some(svc(scan)),
                match &scan.server {
                    ServerBlock::BlockAbsent => {
                        format!(
                            "no server block — defaults apply (port {})",
                            scan.entry.default_port
                        )
                    }
                    _ => format!("server block parses (port {})", scan.effective_port()),
                },
            )),
            ServerBlock::FileAbsent => {}
        }
        checks.extend(known_blocks(scan));
    }
    checks
}

/// The known cross-reference blocks must parse for the join checks to see
/// them; a shape error there is its own diagnosis.
fn known_blocks(scan: &ServiceScan) -> Vec<Check> {
    let result = match scan.entry.name {
        "sentinel" => scan::view::<SentinelView>(scan).map(|r| r.map(|_| ())),
        "rp" => scan::view::<RpView>(scan).map(|r| r.map(|_| ())),
        "ui-htmx" => scan::view::<UiHtmxView>(scan).map(|r| r.map(|_| ())),
        _ => None,
    };
    match result {
        Some(Err(e)) => vec![Check::fail(
            "config.known-blocks",
            Some(svc(scan)),
            format!(
                "a cross-reference block in {} does not parse: {e}",
                scan.config_path.display()
            ),
            None,
        )],
        _ => Vec::new(),
    }
}

// ---- Ports ----

fn ports(ctx: &Context) -> Vec<Check> {
    let mut checks = Vec::new();
    let participants: Vec<&ServiceScan> =
        ctx.scans.iter().filter(|s| ctx.participates(s)).collect();

    let mut by_port: BTreeMap<u16, Vec<&ServiceScan>> = BTreeMap::new();
    for scan in &participants {
        by_port.entry(scan.effective_port()).or_default().push(scan);
    }
    // Ports a fix may not move a service onto: every effective port in use,
    // plus every default a fix already claimed this round.
    let mut claimed: std::collections::BTreeSet<u16> = by_port.keys().copied().collect();
    let mut collided = false;
    for (port, scans) in &by_port {
        // The pattern is the `len() > 1` collision guard: it binds the
        // first member only when at least two services claim the port.
        if let [first, _, ..] = scans.as_slice() {
            collided = true;
            let members = scans
                .iter()
                .map(|s| {
                    let source = match &s.server {
                        ServerBlock::Parsed { .. } => "configured",
                        _ => "default",
                    };
                    format!("{} ({source})", s.entry.name)
                })
                .collect::<Vec<_>>()
                .join(", ");
            // The derivable repair: a configured member whose own catalog
            // default is free goes back to it. A member already at its
            // default, or whose default is taken, is a judgment call — the
            // suggestion text covers it.
            let mut fixes = Vec::new();
            for scan in scans {
                let configured = matches!(&scan.server, ServerBlock::Parsed { .. });
                let default = scan.entry.default_port;
                if configured && default != *port && !claimed.contains(&default) {
                    claimed.insert(default);
                    fixes.push(crate::report::FixOp::SetNumber {
                        service: scan.entry.name.to_string(),
                        pointer: "/server/port".to_string(),
                        value: u64::from(default),
                    });
                }
            }
            checks.push(
                Check::fail(
                    "ports.collision",
                    svc(first),
                    format!(
                        "port {port} is claimed by {} services — {members} — and only \
                         one can bind",
                        scans.len()
                    ),
                    Some(format!(
                        "give each a distinct server.port (defaults: {})",
                        scans
                            .iter()
                            .map(|s| format!("{} {}", s.entry.name, s.entry.default_port))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                )
                .with_fixes(fixes),
            );
        }
    }
    if !collided && !participants.is_empty() {
        let n = by_port.len();
        checks.push(Check::ok(
            "ports.collision",
            None,
            format!(
                "{n} effective port{}, all distinct",
                if n == 1 { "" } else { "s" }
            ),
        ));
    }

    let mut by_discovery: BTreeMap<u16, Vec<&ServiceScan>> = BTreeMap::new();
    for scan in &participants {
        if let Some(port) = scan.discovery_port() {
            by_discovery.entry(port).or_default().push(scan);
        }
    }
    for (port, scans) in &by_discovery {
        // Same shape as the port-collision guard above: at least two
        // responders on the port, with the first bound for attribution.
        if let [first, _, ..] = scans.as_slice() {
            let members = scans
                .iter()
                .map(|s| s.entry.name)
                .collect::<Vec<_>>()
                .join(", ");
            checks.push(Check::fail(
                "ports.discovery-collision",
                svc(first),
                format!(
                    "discovery_port {port} is enabled by {members} — UDP responders \
                     collide; discovery is a per-host opt-in for one driver"
                ),
                Some("remove discovery_port from all but one config".to_string()),
            ));
        }
    }
    checks
}

// ---- Units and privileges (systemd facts) ----

/// The renewal one-shot's unit stem. Sentinel's discovery skips it — a job
/// is not a daemon, and supervising it would restart-loop a failed 3am run
/// — which leaves doctor as the only thing that ever looks at it.
const RENEW_UNIT: &str = "rusty-photon-renew";

/// `units.failed`: the service manager is holding a unit in a failed
/// state. A crashed daemon eventually shows up as a service nobody can
/// reach; a failed **one-shot** shows up as nothing at all — it simply
/// stops doing its job, silently, until someone runs `systemctl
/// list-units` for unrelated reasons. Suggestion-only: doctor starts and
/// resets no units.
fn failed_units(ctx: &Context) -> Vec<Check> {
    let judged: Vec<_> = ctx
        .facts
        .units
        .iter()
        .filter(|unit| unit.failed.is_some())
        .collect();
    if judged.is_empty() {
        // Windows, or a staged scenario with no failure story.
        return Vec::new();
    }
    let failed: Vec<_> = judged
        .iter()
        .filter(|unit| unit.failed == Some(true))
        .collect();
    if failed.is_empty() {
        return vec![Check::ok(
            "units.failed",
            None,
            format!("none of the {} installed units has failed", judged.len()),
        )];
    }
    failed
        .iter()
        .map(|unit| {
            let name = unit.source_name.as_deref().unwrap_or(&unit.name);
            let consequence = if unit.name == RENEW_UNIT {
                " — no certificate is being renewed while it stays that way, which \
                 on an ACME install means every service loses TLS within 90 days"
            } else {
                ""
            };
            Check::fail(
                "units.failed",
                catalog::entry_for_unit(&unit.name).map(|entry| entry.name.to_string()),
                format!(
                    "{name} is in a failed state and stays there until something \
                     clears it{consequence}"
                ),
                Some(failure_suggestion(ctx, name)),
            )
        })
        .collect()
}

fn failure_suggestion(ctx: &Context, unit: &str) -> String {
    match ctx.facts.platform {
        Platform::Macos => format!(
            "`brew services info {unit}` and the service's log say why; \
             `brew services restart {unit}` re-runs it"
        ),
        _ => format!(
            "`journalctl -u {unit} -e` says why; fix that, then `systemctl start \
             {unit}` to re-run a one-shot (or `systemctl reset-failed {unit}` to \
             clear the state for a daemon the timer or a dependency will start)"
        ),
    }
}

fn units_and_privileges(ctx: &Context) -> Vec<Check> {
    let mut checks = Vec::new();
    if ctx.facts.platform != Platform::Linux {
        return checks;
    }
    for unit in &ctx.facts.units {
        let Some(entry) = catalog::entry_for_unit(&unit.name) else {
            continue;
        };
        let Some(path) = &unit.condition_path else {
            continue;
        };
        if !unit.enabled {
            continue;
        }
        if path.exists() {
            checks.push(Check::ok(
                "units.config-gated",
                Some(entry.name.to_string()),
                format!("{} gate {} is satisfied", unit.name, path.display()),
            ));
        } else {
            checks.push(Check::fail(
                "units.config-gated",
                Some(entry.name.to_string()),
                format!(
                    "{} is enabled but its ConditionPathExists gate {} is missing — \
                     installed, enabled, and silently inert",
                    unit.name,
                    path.display()
                ),
                Some(format!(
                    "create {} (the service needs a hand-written config) and start \
                     the unit",
                    path.display()
                )),
            ));
        }
    }
    if ctx.facts.unit("rusty-photon-sentinel").is_some() {
        match ctx.facts.polkit_grants_sentinel_restart {
            Some(true) => checks.push(Check::ok(
                "sentinel.privilege-path",
                Some("sentinel".to_string()),
                "a polkit rule grants sentinel's user manage-units for \
                 rusty-photon-* units"
                    .to_string(),
            )),
            Some(false) => checks.push(Check::fail(
                "sentinel.privilege-path",
                Some("sentinel".to_string()),
                "no polkit rule granting the rusty-photon user \
                 org.freedesktop.systemd1.manage-units for rusty-photon-* units \
                 was found (heuristic scan of the polkit rules directories) — the \
                 packaged sentinel unit runs unprivileged with \
                 NoNewPrivileges=yes, so every restart it attempts will be denied"
                    .to_string(),
                Some(
                    "install the packaged rule (shipped with the sentinel deb/rpm \
                     under /usr/share/polkit-1/rules.d/) or add one under \
                     /etc/polkit-1/rules.d/"
                        .to_string(),
                ),
            )),
            None => {}
        }
    }
    checks
}

// ---- Name joins ----

fn name_joins(ctx: &Context) -> Vec<Check> {
    let mut checks = Vec::new();
    let sentinel_view: Option<SentinelView> =
        ctx.scan("sentinel").and_then(|s| scan::view(s)?.ok());
    let ui_view: Option<UiHtmxView> = ctx.scan("ui-htmx").and_then(|s| scan::view(s)?.ok());

    checks.extend(retired_keys(sentinel_view.as_ref(), ui_view.as_ref()));
    checks.extend(gti_retired_keys(ctx));
    checks.extend(zwo_camera_renamed_values(ctx));
    checks.extend(pier_cam_retired_keys(ctx));
    if let Some(sentinel) = &sentinel_view {
        checks.extend(watchdog_joins(ctx, sentinel));
    }
    checks
}

/// pier-cam's retired client of rp: `mcp_server_url` and `service_auth`.
///
/// pier-cam computes the night from its own `site` and calls nothing of
/// rp's. Judged only beside a `site`, which every pier-cam refuses together
/// with either key: without one, the file may be that of a pier-cam from
/// before the keys retired, which needs them, since doctor ships with
/// sentinel.
fn pier_cam_retired_keys(ctx: &Context) -> Vec<Check> {
    let Some(view) = pier_cam_view(ctx).filter(|view| view.site.is_some()) else {
        return Vec::new();
    };
    let present: Vec<&str> = [
        ("mcp_server_url", view.mcp_server_url.is_some()),
        ("service_auth", view.service_auth.is_some()),
    ]
    .into_iter()
    .filter_map(|(key, present)| present.then_some(key))
    .collect();
    if present.is_empty() {
        return Vec::new();
    }
    let keys = present.join(" and ");
    vec![Check::fail(
        "config.retired-keys",
        Some("pier-cam".to_string()),
        format!(
            "pier-cam.json carries the retired {keys} \u{2014} pier-cam computes the night from its \
             site and calls nothing of rp's, and refuses to start while a key it does not know \
             is present"
        ),
        Some(format!("delete the top-level {keys}")),
    )
    .with_fixes(
        present
            .iter()
            .map(|key| crate::report::FixOp::RemoveKey {
                service: "pier-cam".to_string(),
                pointer: format!("/{key}"),
            })
            .collect(),
    )]
}

/// Retired config keys: sentinel's `services` map (sentinel discovers its
/// services), ui-htmx's whole `drivers` override map (rp's roster is the
/// only device source), and ui-htmx's `sentinel` block (the BFF restarts
/// nothing). The first two fail the service's own strict load, so the key
/// keeps the service from starting. Installs an earlier doctor fixed carry
/// the `sentinel` block, which ui-htmx ignores with a warning, so its check
/// warns: dead weight, deleted by the same fix.
fn retired_keys(sentinel: Option<&SentinelView>, ui: Option<&UiHtmxView>) -> Vec<Check> {
    let mut checks = Vec::new();
    if sentinel.is_some_and(|s| s.services.is_some()) {
        checks.push(
            Check::fail(
                "config.retired-keys",
                Some("sentinel".to_string()),
                "sentinel.json carries the retired services map — sentinel discovers \
                 its services from the platform service manager now, and refuses to \
                 start while the key is present"
                    .to_string(),
                Some(
                    "delete the top-level \"services\" key; supervision needs no \
                     replacement config"
                        .to_string(),
                ),
            )
            .with_fixes(vec![crate::report::FixOp::RemoveKey {
                service: "sentinel".to_string(),
                pointer: "/services".to_string(),
            }]),
        );
    }
    if ui.is_some_and(|u| u.drivers.is_some()) {
        checks.push(
            Check::fail(
                "config.retired-keys",
                Some("ui-htmx".to_string()),
                "ui-htmx.json carries the retired drivers override map — rp's \
                 equipment roster is the only device source now, and ui-htmx \
                 refuses to start while the key is present"
                    .to_string(),
                Some(
                    "delete the top-level \"drivers\" key; devices belong in rp's \
                     equipment roster"
                        .to_string(),
                ),
            )
            .with_fixes(vec![crate::report::FixOp::RemoveKey {
                service: "ui-htmx".to_string(),
                pointer: "/drivers".to_string(),
            }]),
        );
    }
    if ui.is_some_and(|u| u.sentinel.is_some()) {
        checks.push(
            Check::warn(
                "config.retired-keys",
                Some("ui-htmx".to_string()),
                "ui-htmx.json carries the retired sentinel block — the web UI no \
                 longer restarts services (Sentinel's dashboard does), and ui-htmx \
                 ignores the block with a warning at start"
                    .to_string(),
                Some(
                    "delete the top-level \"sentinel\" key; restarts are on \
                     Sentinel's own dashboard"
                        .to_string(),
                ),
            )
            .with_fixes(vec![crate::report::FixOp::RemoveKey {
                service: "ui-htmx".to_string(),
                pointer: "/sentinel".to_string(),
            }]),
        );
    }
    checks
}

/// star-adventurer-gti's retired `mount.flip_policy.flip_range_hours`:
/// pier side is derived from the CW exclusion zone alone. The service's
/// own self-created default config wrote it, so every install upgraded
/// from before the removal has it — and the strict load refuses to start
/// over it. The remedy is deletion; nothing replaces it.
fn gti_retired_keys(ctx: &Context) -> Vec<Check> {
    const POINTER: &str = "/mount/flip_policy/flip_range_hours";
    let carries_it = ctx
        .scan("star-adventurer-gti")
        .and_then(ServiceScan::value)
        .is_some_and(|v| v.pointer(POINTER).is_some());
    if !carries_it {
        return Vec::new();
    }
    vec![Check::fail(
        "config.retired-keys",
        Some("star-adventurer-gti".to_string()),
        "star-adventurer-gti.json carries the retired mount.flip_policy.flip_range_hours \
         — pier side is derived from the CW exclusion zone alone now, and \
         star-adventurer-gti refuses to start while the key is present"
            .to_string(),
        Some(
            "delete mount.flip_policy.flip_range_hours; the CW exclusion zone already \
             decides which targets each side can reach"
                .to_string(),
        ),
    )
    .with_fixes(vec![crate::report::FixOp::RemoveKey {
        service: "star-adventurer-gti".to_string(),
        pointer: POINTER.to_string(),
    }])]
}

/// zwo-camera's `max_adu_reporting` values, renamed by what each reports:
/// `saturation_threshold` is `sensor_ceiling`, `container_full_scale` is
/// `zwo_driver`. The service's self-created default config wrote the field,
/// so every install upgraded from before the rename carries a former name,
/// and the strict load refuses to start over it.
///
/// Doctor ships with sentinel, so it can meet a zwo-camera from before the
/// rename, which refuses the new names. The default is therefore deleted
/// rather than renamed: both versions read an absent field as the same
/// contract. Only `container_full_scale`, which an operator chose, takes its
/// new name.
fn zwo_camera_renamed_values(ctx: &Context) -> Vec<Check> {
    const POINTER: &str = "/max_adu_reporting";
    let Some(former) = ctx
        .scan("zwo-camera")
        .and_then(ServiceScan::value)
        .and_then(|v| v.pointer(POINTER))
        .and_then(serde_json::Value::as_str)
    else {
        return Vec::new();
    };
    let service = "zwo-camera".to_string();
    let (current, suggestion, fix) = match former {
        "saturation_threshold" => (
            "sensor_ceiling",
            "delete max_adu_reporting: absent, it is the default contract under either name",
            crate::report::FixOp::RemoveKey {
                service: service.clone(),
                pointer: POINTER.to_string(),
            },
        ),
        "container_full_scale" => (
            "zwo_driver",
            "set max_adu_reporting to \"zwo_driver\", the same contract under its new name",
            crate::report::FixOp::SetString {
                service: service.clone(),
                pointer: POINTER.to_string(),
                value: "zwo_driver".to_string(),
            },
        ),
        _ => return Vec::new(),
    };
    vec![Check::fail(
        "config.retired-keys",
        Some(service),
        format!(
            "zwo-camera.json names max_adu_reporting \"{former}\", the former name of \
             \"{current}\" — a zwo-camera from the rename on refuses to start while the \
             file has it"
        ),
        Some(suggestion.to_string()),
    )
    .with_fixes(vec![fix])]
}

/// The installed rusty-photon units' service names (unit minus the prefix) —
/// what sentinel's discovery will resolve restart names against.
fn discovered_service_names(ctx: &Context) -> Vec<String> {
    ctx.facts
        .units
        .iter()
        .filter_map(|u| u.name.strip_prefix("rusty-photon-"))
        .map(str::to_string)
        .collect()
}

fn watchdog_joins(ctx: &Context, sentinel: &SentinelView) -> Vec<Check> {
    let mut checks = Vec::new();
    if ctx.mode != Mode::Packaged {
        return checks;
    }
    let Some(watchdog) = &sentinel.operation_watchdog else {
        return checks;
    };
    let discovered = discovered_service_names(ctx);
    for (family, operation) in &watchdog.operations {
        let Some(service) = &operation.service else {
            continue;
        };
        if !discovered.iter().any(|name| name == service) {
            checks.push(Check::fail(
                "joins.watchdog-service",
                Some("sentinel".to_string()),
                format!(
                    "operation_watchdog.operations.{family}.service names \
                     \"{service}\", but no rusty-photon-{service} unit is installed \
                     — sentinel's discovery will never resolve it, so the \
                     watchdog's ladder degrades to notify-only"
                ),
                Some(format!("installed services are: {}", discovered.join(", "))),
            ));
        }
    }
    checks
}

// ---- URL conventions ----

fn url_conventions(ctx: &Context) -> Vec<Check> {
    let mut checks = Vec::new();
    let carries_suffix = |url: &str| url.trim_end_matches('/').ends_with("/api/v1");
    let stripped = |url: &str| {
        url.trim_end_matches('/')
            .trim_end_matches("/api/v1")
            .to_string()
    };
    let spurious = |service: &str, field: String, url: &str| {
        Check::warn(
            "urls.spurious-suffix",
            Some(service.to_string()),
            format!(
                "{field} ({url}) carries /api/v1, but this client appends it \
                 itself — requests would double the prefix and 404"
            ),
            Some(format!("use {}", stripped(url))),
        )
    };
    // rp's alpaca_url lives inside the device-usage block doctor checks but
    // does not own (docs/services/doctor.md §URL conventions): suggestion
    // only, never a fix.
    if let Some(rp) = ctx.scan("rp").and_then(|s| scan::view::<RpView>(s)?.ok()) {
        for url in rp.alpaca_urls() {
            if carries_suffix(&url) {
                checks.push(spurious("rp", "an equipment alpaca_url".to_string(), &url));
            }
        }
    }
    checks
}

// ---- TLS and auth ----

/// `tls.ownership`: everything the install reads must belong to the config
/// root's owner. The provisioning pass and every renewal end by aligning
/// the tree (docs/services/doctor.md §Ownership under sudo), so a
/// mismatch means a run that could not — an unprivileged doctor next to
/// material an earlier `sudo` left behind. Material a service reads fails
/// (a key it does not own is a handshake that never happens); anything
/// else in the tree warns, because renewal skips it too. Unix only:
/// Windows and a config root doctor cannot stat have no owner to compare.
fn pki_ownership(ctx: &Context) -> Vec<Check> {
    let Some(ownership) = crate::provision::pki_ownership(&ctx.config_dir) else {
        return Vec::new();
    };
    ownership_checks(ctx, &ownership)
}

/// The judgment half of `tls.ownership`, over an already-gathered tree —
/// which is what makes both the fail and the warn arm reachable without
/// the privileges it takes to create a cross-owned file.
fn ownership_checks(ctx: &Context, ownership: &crate::provision::PkiOwnership) -> Vec<Check> {
    if ownership.examined == 0 {
        return Vec::new();
    }
    let (uid, gid) = (ownership.uid, ownership.gid);
    let (material, strays): (Vec<_>, Vec<_>) = ownership
        .mismatched
        .iter()
        .partition(|entry| entry.essential);
    if material.is_empty() && strays.is_empty() {
        return vec![Check::ok(
            "tls.ownership",
            None,
            format!(
                "all {} pki entries belong to the config root's owner (uid {uid}, \
                 gid {gid})",
                ownership.examined
            ),
        )];
    }

    let mut checks = Vec::new();
    if !material.is_empty() {
        checks.push(Check::fail(
            "tls.ownership",
            None,
            format!(
                "material the services read does not belong to the config root's \
                 owner (uid {uid}, gid {gid}): {} — a service cannot read a key it \
                 does not own, so its next start serves no TLS, and the renewal \
                 timer (which runs as that user) cannot renew it either",
                relative_names(ctx, &material)
            ),
            Some(format!(
                "run `sudo rusty-photon-doctor --fix` — its provisioning pass hands \
                 the tree over — or `sudo chown {uid}:{gid} <path>` per entry"
            )),
        ));
    }
    if !strays.is_empty() {
        checks.push(Check::warn(
            "tls.ownership",
            None,
            format!(
                "the pki tree also holds entries that belong to someone else and \
                 that nothing reads (uid {uid}, gid {gid} expected): {} — renewal \
                 leaves them alone rather than failing over them, so they are \
                 reported here instead",
                relative_names(ctx, &strays)
            ),
            Some(format!(
                "`sudo chown {uid}:{gid} <path>` if they belong to the install, or \
                 delete them; `ca.srl` is openssl's serial counter from a \
                 hand-minted certificate and is safe to remove"
            )),
        ));
    }
    checks
}

/// Mismatching entries as config-root-relative paths, capped so a wholly
/// foreign-owned tree names a few files instead of forty.
fn relative_names(ctx: &Context, entries: &[&crate::provision::OwnershipMismatch]) -> String {
    const SHOWN: usize = 5;
    let mut names: Vec<String> = entries
        .iter()
        .take(SHOWN)
        .map(|entry| {
            entry
                .path
                .strip_prefix(&ctx.config_dir)
                .unwrap_or(&entry.path)
                .display()
                .to_string()
        })
        .collect();
    let more = entries.len().saturating_sub(SHOWN);
    if more > 0 {
        names.push(format!("and {more} more"));
    }
    names.join(", ")
}

fn tls_and_auth(ctx: &Context) -> Vec<Check> {
    let mut checks = Vec::new();
    for scan in ctx.scans.iter().filter(|s| ctx.participates(s)) {
        checks.extend(tls_auth_absent(ctx, scan));
        let Some(server) = scan.server() else {
            continue;
        };
        if let Some(tls) = &server.tls {
            // Per path: empty or absent-on-disk is a failure; a relative
            // path is ungradable — the service resolves it against its own
            // working directory (`TlsConfig::resolved_*_path` only expands
            // `~`), which doctor cannot know, so claiming presence either
            // way would be a guess.
            let mut missing: Vec<String> = Vec::new();
            let mut relative: Vec<String> = Vec::new();
            for (raw, resolved) in [
                (&tls.cert, tls.resolved_cert_path()),
                (&tls.key, tls.resolved_key_path()),
            ] {
                if raw.trim().is_empty() {
                    missing.push("<empty path>".to_string());
                } else if !resolved.is_absolute() {
                    relative.push(raw.clone());
                } else if !resolved.is_file() {
                    missing.push(raw.clone());
                }
            }
            if !missing.is_empty() {
                checks.push(Check::fail(
                    "tls.paths",
                    Some(svc(scan)),
                    format!(
                        "server.tls points at missing material: {} — the service \
                         will refuse to serve at next start",
                        missing.join(", ")
                    ),
                    Some(
                        "generate certs (`doctor tls issue`, or `doctor --fix` to also \
                         wire the config) or fix the paths"
                            .to_string(),
                    ),
                ));
            } else if !relative.is_empty() {
                checks.push(Check::warn(
                    "tls.paths",
                    Some(svc(scan)),
                    format!(
                        "server.tls uses relative paths ({}): the service resolves \
                         them against its own working directory, which doctor \
                         cannot know, so the material cannot be judged",
                        relative.join(", ")
                    ),
                    Some(
                        "use absolute paths — doctor-issued material always is, and \
                         `doctor --fix` writes absolute paths"
                            .to_string(),
                    ),
                ));
            } else {
                checks.push(Check::ok(
                    "tls.paths",
                    Some(svc(scan)),
                    "TLS cert and key exist".to_string(),
                ));
            }
            // Expiry is judged only when tls.paths is clean — a missing or
            // ungradable pair stays tls.paths' concern, and an expiry
            // verdict beside a failing pair would read as contradictory.
            let cert_file = tls.resolved_cert_path();
            if missing.is_empty() && relative.is_empty() {
                checks.push(tls_expiry(ctx, scan, &cert_file));
            }
        }
        if server.auth.is_some() && server.tls.is_none() {
            checks.push(Check::warn(
                "tls.auth-without-tls",
                Some(svc(scan)),
                "server.auth without server.tls sends HTTP Basic credentials in \
                 cleartext on the wire"
                    .to_string(),
                Some("add a server.tls block: Basic auth needs TLS".to_string()),
            ));
        }
    }
    checks.extend(auth_mismatch(ctx));
    checks
}

/// The D6a absent checks: an installed service without a `server.tls` /
/// `server.auth` block serves plain, unauthenticated HTTP. Legal (absent
/// means off) and fixable: each check plans the whole-block write the
/// provisioning pass applies. The `auth` plan needs the observatory
/// credential, so it appears only once `pki/credential` exists (under
/// `--fix` the material pass runs first).
fn tls_auth_absent(ctx: &Context, scan: &ServiceScan) -> Vec<Check> {
    if matches!(scan.server, ServerBlock::FileAbsent) {
        // No config file at all — never started, or one that existed was
        // removed. Doctor cannot tell which, and either way there is no
        // file for provisioning to write into (unlike the cases below);
        // see `tls_auth_file_absent`.
        return tls_auth_file_absent(scan);
    }
    if scan.value().is_none() {
        // Unreadable or invalid JSON: the read-level checks own the
        // diagnosis, and provisioning has nothing to write into.
        return Vec::new();
    }
    let (tls_absent, auth_absent, server_key_present) = match &scan.server {
        ServerBlock::Parsed { server, .. } => (server.tls.is_none(), server.auth.is_none(), true),
        // Valid JSON without a server key: the service applies its plain
        // HTTP defaults, so both blocks are absent.
        ServerBlock::BlockAbsent => (true, true, false),
        // An unparseable block is config.server-shape's diagnosis; writing
        // into it would be guesswork — what that costs is reported once,
        // as `config.checks-skipped`, beside that failure. FileAbsent is
        // handled by the early return above and kept in the match so it
        // stays exhaustive if that return is ever removed.
        ServerBlock::Invalid(_) | ServerBlock::FileAbsent => return Vec::new(),
    };
    let name = scan.entry.name;
    let mut checks = Vec::new();
    if tls_absent {
        // On an ACME install the fix points at the shared wildcard pair —
        // never at freshly issued self-signed material, which the flipped
        // fleet's clients cannot verify. While the pair is missing,
        // conjuring it is renewal's job, so no fix is planned.
        let acme = crate::provision::acme_active(&ctx.config_dir);
        let tls_value = if acme {
            crate::provision::acme_tls_block_value(&ctx.config_dir)
        } else {
            Some(crate::provision::tls_block_value(&ctx.config_dir, name))
        };
        let fixes = match tls_value {
            Some(tls_value) if server_key_present => vec![crate::report::FixOp::SetObject {
                service: name.to_string(),
                pointer: "/server/tls".to_string(),
                value: tls_value,
            }],
            // No server key at all: the block is created whole, keeping the
            // port the service would have defaulted to.
            Some(tls_value) => vec![crate::report::FixOp::SetObject {
                service: name.to_string(),
                pointer: "/server".to_string(),
                value: serde_json::json!({ "port": scan.entry.default_port, "tls": tls_value }),
            }],
            None => Vec::new(),
        };
        let suggestion = if fixes.is_empty() {
            "this is an ACME install (acme.json present) but the wildcard pair is \
             missing — run `doctor tls renew` to obtain it, then `doctor --fix` to \
             wire the config"
        } else if acme {
            "run `doctor --fix` to point server.tls at the ACME wildcard pair \
             (services pick it up at next restart)"
        } else {
            "run `doctor --fix` to issue a certificate and turn TLS on \
             (services pick it up at next restart)"
        };
        checks.push(
            Check::warn(
                "tls.absent",
                Some(svc(scan)),
                format!("{name} has no server.tls block — it serves plain HTTP"),
                Some(suggestion.to_string()),
            )
            .with_fixes(fixes),
        );
    }
    if auth_absent {
        let fixes = plan_auth_block(ctx).map_or_else(Vec::new, |value| {
            vec![crate::report::FixOp::SetObject {
                service: name.to_string(),
                pointer: "/server/auth".to_string(),
                value,
            }]
        });
        checks.push(
            Check::warn(
                "auth.absent",
                Some(svc(scan)),
                format!("{name} has no server.auth block — it answers unauthenticated"),
                Some(
                    "run `doctor --fix` to mint the observatory credential and turn \
                     auth on (services pick it up at next restart)"
                        .to_string(),
                ),
            )
            .with_fixes(fixes),
        );
    }
    checks
}

/// `tls.absent`/`auth.absent` for a self-defaulting installed service with
/// no config file on disk. Doctor cannot tell whether the service has
/// simply never started, or a config that once existed was deleted — either
/// way, the next (re)start serves plain, unauthenticated HTTP, and that is
/// worth surfacing loudly rather than leaving to the generic
/// `inventory.unit-without-config` "never started" reading, which does not
/// say so.
///
/// Config-gated services (`scan.entry.config_gated`) stay out: they hard-
/// require an operator-written file and cannot start without one, so they
/// never reach plain HTTP this way — `inventory.unit-without-config` /
/// `units.config-gated` already own that story.
///
/// Unfixable, unlike the sibling checks above: `--fix` has no file to write
/// a `server.tls`/`server.auth` block into, so no `FixOp` is planned — the
/// suggestion is to hand-write the config, or start the service once so it
/// self-creates one, then re-run `doctor --fix`.
fn tls_auth_file_absent(scan: &ServiceScan) -> Vec<Check> {
    if scan.entry.config_gated {
        return Vec::new();
    }
    let name = scan.entry.name;
    let path = scan.config_path.display();
    let remedy = format!(
        "no {path} to provision — create it yourself (an empty `{{}}` is enough) \
         or start the service once so it self-creates defaults, then run \
         `doctor --fix` to provision server.tls/server.auth into it"
    );
    vec![
        Check::warn(
            "tls.absent",
            Some(svc(scan)),
            format!(
                "{name} has no config file at {path} — it will serve plain HTTP \
                 the next time it starts, whether it has never started or its \
                 config was removed"
            ),
            Some(remedy.clone()),
        ),
        Check::warn(
            "auth.absent",
            Some(svc(scan)),
            format!(
                "{name} has no config file at {path} — it will answer \
                 unauthenticated the next time it starts, whether it has never \
                 started or its config was removed"
            ),
            Some(remedy),
        ),
    ]
}

/// The `server.auth` block value for one service: the observatory username
/// and a fresh Argon2id hash of the minted credential. `None` until the
/// credential exists.
fn plan_auth_block(ctx: &Context) -> Option<serde_json::Value> {
    let password = crate::provision::read_credential(&ctx.config_dir)?;
    match rp_auth::credentials::hash_password(&password) {
        Ok(hash) => Some(serde_json::json!({
            "username": crate::provision::CREDENTIAL_USERNAME,
            "password_hash": hash,
        })),
        Err(e) => {
            tracing::warn!("could not hash the observatory credential: {e}");
            None
        }
    }
}

/// `auth.mismatch`: sentinel's `service_auth` plaintext must verify
/// (Argon2id) against each installed service's `server.auth` hash, or its
/// authenticated probes will 401. Suggestion-only — hand-set credentials
/// are operator intent, so doctor reports the pair and points at
/// `doctor auth rotate`.
fn auth_mismatch(ctx: &Context) -> Vec<Check> {
    let mut checks = Vec::new();
    let Some(sentinel_scan) = ctx.scan("sentinel").filter(|s| ctx.participates(s)) else {
        return checks;
    };
    let Some(sentinel) = scan::view::<SentinelView>(sentinel_scan).and_then(Result::ok) else {
        return checks;
    };
    let Some(client) = sentinel.service_auth else {
        return checks;
    };
    let (Some(username), Some(password)) = (client.username, client.password) else {
        return checks;
    };
    for scan in ctx.scans.iter().filter(|s| ctx.participates(s)) {
        if scan.entry.name == "sentinel" {
            // service_auth is for the supervised peers; sentinel does not
            // probe itself.
            continue;
        }
        let Some(auth) = scan.server().and_then(|s| s.auth.as_ref()) else {
            continue;
        };
        let username_matches = auth.username == username;
        if username_matches && rp_auth::credentials::verify_password(&password, &auth.password_hash)
        {
            continue;
        }
        let what = if username_matches {
            "password does not verify against"
        } else {
            "username does not match"
        };
        checks.push(Check::warn(
            "auth.mismatch",
            Some(svc(scan)),
            format!(
                "sentinel's service_auth {what} {}'s server.auth — its \
                 authenticated probes will get 401s",
                scan.entry.name
            ),
            Some(
                "run `doctor auth rotate` to re-mint the observatory credential \
                 and re-align every copy, or fix the pair by hand"
                    .to_string(),
            ),
        ));
    }
    checks
}

/// `tls.expiry` (D6b): grade an existing configured certificate's
/// `not_after`. Expired or unparseable fails — rustls loads an expired
/// certificate cleanly and only *clients* reject the handshake, so without
/// this check the failure surfaces as every client erroring at night.
/// Inside the renewal window warns. Suggestion-only: renewal belongs on
/// the platform timer, so `--fix` never renews.
fn tls_expiry(ctx: &Context, scan: &ServiceScan, cert_file: &Path) -> Check {
    let suggestion = "run `doctor tls renew` (the platform timer's command) for \
                      doctor-issued material (`doctor tls issue --force` re-issues \
                      it with fresh SANs); the ACME wildcard renews only while \
                      `acme.json` still sits beside the configs — re-run `doctor \
                      tls issue --acme` if it is gone; a certificate doctor did \
                      not issue must be replaced by whatever issued it"
        .to_string();
    let pem = match std::fs::read_to_string(cert_file) {
        Ok(pem) => pem,
        Err(e) => {
            return Check::fail(
                "tls.expiry",
                Some(svc(scan)),
                format!("{} could not be read: {e}", cert_file.display()),
                Some(suggestion),
            )
        }
    };
    let not_after = match crate::provision::expiry::not_after(&pem) {
        Ok(not_after) => not_after,
        Err(e) => {
            return Check::fail(
                "tls.expiry",
                Some(svc(scan)),
                format!(
                    "{} is not a parseable certificate ({e}) — the service \
                     cannot serve it",
                    cert_file.display()
                ),
                Some(suggestion),
            )
        }
    };
    let now = time::OffsetDateTime::now_utc();
    if not_after <= now {
        return Check::fail(
            "tls.expiry",
            Some(svc(scan)),
            format!(
                "{} expired {not_after} — the server still loads it, and every \
                 client rejects the handshake",
                cert_file.display()
            ),
            Some(suggestion),
        );
    }
    let window_days = expiry_window_days(ctx, cert_file);
    // `not_after - now <= window` rearranged through `checked_sub` so the
    // subtraction is total: an underflowing window start means the window
    // opened before representable time — certainly inside it.
    if not_after
        .checked_sub(time::Duration::days(window_days))
        .is_none_or(|window_start| window_start <= now)
    {
        return Check::warn(
            "tls.expiry",
            Some(svc(scan)),
            format!(
                "{} expires {not_after}, inside its {window_days}-day renewal \
                 window",
                cert_file.display()
            ),
            Some(suggestion),
        );
    }
    Check::ok(
        "tls.expiry",
        Some(svc(scan)),
        format!("certificate valid until {not_after}"),
    )
}

/// The warn window: 30 days for self-signed material,
/// `renewal_days_before_expiry` from `acme.json` for the ACME wildcard
/// pair.
fn expiry_window_days(ctx: &Context, cert_file: &Path) -> i64 {
    if cert_file.file_name().is_some_and(|n| n == "acme-cert.pem") {
        if let Ok(config) =
            crate::provision::acme_config::load_acme_config(&ctx.config_dir.join("acme.json"))
        {
            return i64::from(config.renewal_days_before_expiry);
        }
    }
    30
}

// ---- Client-target joins ----
//
// A client's config points a URL (or, for sentinel's monitors, a
// scheme/host/port triple) at another catalog service. These checks join
// that URL against the *named* service's own `server.tls`/`server.auth`:
// without the join, a provisioning pass that turns a target TLS-on and
// auth-on leaves every client dialling it over `http://` without a
// credential, and no service-local check says so
// (docs/services/doctor.md §Client-target joins).

/// Doctor diagnoses one config directory, so a client→target join only
/// resolves when the URL's host names *this* machine — a different host
/// names a service in a config file doctor cannot see. This covers every
/// client target's shipped default (all loopback). Compared
/// ASCII-case-insensitively: DNS names are case-insensitive, and while a
/// URL host arrives lowercased by the parser, a monitor's discrete
/// `host` field reaches this check exactly as the config spells it.
fn is_loopback_host(host: &str) -> bool {
    ["127.0.0.1", "localhost", "::1"]
        .iter()
        .any(|l| host.eq_ignore_ascii_case(l))
}

/// The one local, participating catalog service a client's `host:port`
/// names, or `None` when the host is not this machine, no service claims
/// the port, the service's own block does not parse or its config file
/// does not exist (`config.server-shape` owns that diagnosis; writing a
/// join verdict against an unreadable or absent block would be
/// guesswork — mirrors `tls_auth_absent`'s identical distinction), or
/// more than one participating service claims the port — an ambiguous
/// join `ports.collision` already reports as its own `fail`, so this
/// self-limits rather than guessing which of the colliding services the
/// client actually meant. A config file that simply omits `server`
/// entirely (`ServerBlock::BlockAbsent`) is not guesswork, though — it is
/// the documented "plain HTTP, no auth, catalog default port" state, so
/// it still resolves.
///
/// On an ACME install one more host shape joins: exactly
/// `<svc>.<domain>`, `domain` read from `acme.json` and `<svc>` the
/// port-matched service's own catalog name — the flip rewrites client
/// URLs onto exactly those names, and the join family must keep judging
/// them (and the `--fix` loop verifying its own rewrites) afterwards. An
/// absent or unreadable `acme.json` keeps the loopback-only shape,
/// mirroring the aggregation probes' domain handling.
pub(crate) fn resolve_join_target<'a>(
    ctx: &'a Context,
    host: &str,
    port: u16,
) -> Option<&'a ServiceScan> {
    let mut matches = ctx.scans.iter().filter(|s| {
        ctx.participates(s)
            && !matches!(s.server, ServerBlock::Invalid(_) | ServerBlock::FileAbsent)
            && s.effective_port() == port
    });
    let target = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    if is_loopback_host(host) {
        return Some(target);
    }
    let domain = crate::provision::active_acme_config(&ctx.config_dir)?.domain;
    // Case-insensitive for the same reason as `is_loopback_host`: DNS
    // names are, and a monitor's `host` field arrives config-spelled.
    host.eq_ignore_ascii_case(&format!("{}.{domain}", target.entry.name))
        .then_some(target)
}

/// Whether `target`'s configured certificate is the ACME wildcard pair —
/// publicly trusted, so an absent client `ca_cert_path` is not a problem —
/// versus doctor's self-signed CA, which every client must be told to
/// trust explicitly. Mirrors `expiry_window_days`'s file-name convention.
fn target_uses_acme_cert(target: &ServiceScan) -> bool {
    target
        .server()
        .and_then(|s| s.tls.as_ref())
        .is_some_and(|tls| {
            tls.resolved_cert_path()
                .file_name()
                .is_some_and(|n| n == "acme-cert.pem")
        })
}

/// The scheme a target's current TLS state calls for — the single
/// source of truth every scheme-mismatch check and fix compares
/// against, so a garbage/unsupported scheme (e.g. `ftp`) is judged the
/// same way everywhere rather than silently matching by accident.
const fn expected_scheme(target_tls_on: bool) -> &'static str {
    if target_tls_on {
        "https"
    } else {
        "http"
    }
}

/// Parse a client URL into `(scheme, host, port)` — `None` when it does
/// not parse or omits an explicit port (every rusty-photon service URL
/// carries one; a bare default like `https://host/` names nothing in the
/// catalog anyway).
pub(crate) fn parse_target_url(url: &str) -> Option<(String, String, u16)> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_string();
    let port = parsed.port()?;
    Some((parsed.scheme().to_string(), host, port))
}

/// Rewrite a URL's scheme, preserving everything after `://` byte-for-byte —
/// the `--fix` value for a client target whose scheme lives inside a full
/// URL string. A parse-and-reserialize round trip (`Url::set_scheme` +
/// `to_string`) would normalize an origin-only URL by appending a trailing
/// `/` (`http://host:port` becomes `http://host:port/`), and a client that
/// concatenates a `/`-prefixed path onto its base URL without trimming
/// would turn the healthy URL into a double-slashed one that 404s.
fn rewrite_scheme(url: &str, new_scheme: &str) -> Option<String> {
    reqwest::Url::parse(url).ok()?;
    // Split on the literal separator rather than stripping `Url::scheme()`
    // (which the `url` crate lowercases) off the raw string — that would
    // silently fail to strip an input like `HTTP://host:port`.
    let (_, rest) = url.split_once("://")?;
    Some(format!("{new_scheme}://{rest}"))
}

/// Rewrite a URL's host, preserving everything on either side
/// byte-for-byte — the `--fix` value for a loopback client URL against an
/// ACME target, whose wildcard SAN `*.<domain>` can never match a
/// loopback address. Same no-round-trip rationale as [`rewrite_scheme`].
/// `None` when the URL does not parse, omits an explicit port (such a URL
/// never resolves a join in the first place), or its authority does not
/// start with the parsed host exactly as written (e.g. userinfo, or
/// unusual casing) — bailing plans no fix rather than splicing a guess.
fn rewrite_host(url: &str, new_host: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    parsed.port()?;
    let host = parsed.host_str()?;
    let (scheme, rest) = url.split_once("://")?;
    // An IPv6 host serializes bracketed in the URL but `host_str()` may
    // or may not carry the brackets depending on the `url` crate's
    // parse path — accept either spelling of the prefix.
    let after_host = rest
        .strip_prefix(host)
        .or_else(|| rest.strip_prefix(&format!("[{host}]")))?;
    Some(format!("{scheme}://{new_host}{after_host}"))
}

/// Where a client target's address lives in the client's schema — one
/// full URL string, or discrete scheme/host/port fields (sentinel's
/// monitors). The split is what lets [`plan_address`] compose a URL
/// field's scheme and host rewrites into a single written value while
/// fixing discrete fields independently.
enum TargetLocator {
    /// A full URL string field (`https://host:port/path`).
    Url { url: String, pointer: String },
    /// Discrete address fields, parsed out of the client's own schema.
    /// `host_field` is the host field's dotted display name — the URL
    /// shape reuses the transport field's for both legs.
    Parts {
        scheme: String,
        host: String,
        port: u16,
        scheme_pointer: String,
        host_pointer: String,
        host_field: String,
    },
}

/// A client target's credential field: where `joins.client-auth` reads
/// the current value and where its fix writes the observatory credential.
struct AuthTarget {
    /// Dotted display name (`rp.auth`, `monitors[0].auth`, …).
    field: String,
    /// Already-escaped JSON pointer to the credential object.
    pointer: String,
    /// The configured credential, when present.
    current: Option<ClientAuthView>,
}

/// One entry in the client-target registry: a field in `client`'s config
/// that names another catalog service, with the CA-trust and credential
/// pointers the join checks judge and fix. The registry builders
/// ([`client_targets`]) are pure data extraction from the scanned views;
/// [`judge_client_target`] turns each entry into checks, so every
/// current and future client target shares one set of rewrite rules
/// (docs/services/doctor.md §Client-target joins).
struct ClientTarget {
    /// Catalog name of the client service the verdicts file against.
    client: &'static str,
    /// Dotted display name of the pointing field, for check details.
    transport_field: String,
    locator: TargetLocator,
    /// CA-trust field as `(pointer, already_present)` — ui-htmx's
    /// per-target `ca_cert_path`, rp's and sentinel's single top-level
    /// `ca_cert`, an MCP client's `ca_cert` beside its pair.
    ca_cert: (String, bool),
    /// `None` for the targets with no per-target credential field, whose
    /// credential is the client's shared `service_auth` pair: the
    /// watchdog's `rp_url` (`auth.mismatch`'s territory already) and the
    /// MCP clients' URLs of rp (the provisioning pass's to write).
    auth: Option<AuthTarget>,
}

/// Scheme and host divergences between a client's configured address and
/// its resolved target, with the fix ops that converge them — built by
/// [`plan_address`], which knows whether the address lives in one URL
/// string (scheme and host rewrites must compose into a single written
/// value) or in discrete fields (sentinel's monitors).
#[derive(Default)]
struct AddressDivergence {
    problems: Vec<String>,
    fixes: Vec<crate::report::FixOp>,
}

/// Judge `target`'s address as the client declares it — the scheme leg
/// (does it match the target's `server.tls` state) and, on an ACME
/// install, the host leg (the wildcard's only SAN is `*.<domain>`, so a
/// loopback host fails hostname verification no matter the scheme). The
/// host fix moves the client onto the target's public name
/// `<svc>.<domain>`; an `acme.json` declaring the staging endpoint
/// withholds that fix while still reporting the break — doctor never
/// converges clients onto a publicly-untrusted certificate
/// (docs/services/doctor.md §Client-target joins).
///
/// `scheme`/`host` arrive pre-parsed from [`judge_client_target`], which
/// already dropped any entry whose URL does not parse.
fn plan_address(
    ctx: &Context,
    client_service: &str,
    client_field: &str,
    locator: &TargetLocator,
    scheme: &str,
    host: &str,
    target: &ServiceScan,
) -> AddressDivergence {
    let mut divergence = AddressDivergence::default();
    let host_field = match locator {
        TargetLocator::Url { .. } => client_field,
        TargetLocator::Parts { host_field, .. } => host_field,
    };
    let target_tls_on = target.server().is_some_and(|s| s.tls.is_some());
    let expected = expected_scheme(target_tls_on);
    let scheme_diverges = !scheme.eq_ignore_ascii_case(expected);
    if scheme_diverges {
        divergence.problems.push(format!(
            "{client_field} uses {scheme}, but {} {} TLS",
            target.entry.name,
            if target_tls_on {
                "serves"
            } else {
                "does not serve"
            }
        ));
    }

    let mut new_host = None;
    if target_tls_on && target_uses_acme_cert(target) && is_loopback_host(host) {
        match crate::provision::active_acme_config(&ctx.config_dir) {
            Some(acme) => {
                let public_name = format!("{}.{}", target.entry.name, acme.domain);
                let staging_clause = if staging_withheld(ctx, &acme) {
                    "; acme.json declares the staging endpoint, so `doctor --fix` will \
                     not converge clients onto a publicly-untrusted certificate — \
                     rehearse in a scratch --config-dir, or reissue against production"
                } else {
                    new_host = Some(public_name);
                    ""
                };
                divergence.problems.push(format!(
                    "{host_field} points at {host}, but {}'s ACME wildcard certificate \
                     only matches *.{} names, so hostname verification fails{staging_clause}",
                    target.entry.name, acme.domain
                ));
            }
            // The wildcard pair is what the target serves regardless of
            // whether acme.json still reads, so the break is real either
            // way — report it; only the fix needs the domain. Mirrors
            // the CA leg's report-without-material shape below.
            None => divergence.problems.push(format!(
                "{host_field} points at {host}, but {} serves the ACME wildcard pair, \
                 whose *.<domain> name can never match a loopback host — and acme.json \
                 is missing or unreadable, so the public name cannot be derived for a \
                 fix",
                target.entry.name
            )),
        }
    }

    match locator {
        TargetLocator::Url { url, pointer } => {
            // Scheme and host rewrites compose into one written value —
            // two SetString ops on the same pointer would silently drop
            // whichever applied first.
            let mut value = Some(url.clone());
            if scheme_diverges {
                value = value.and_then(|v| rewrite_scheme(&v, expected));
            }
            if let Some(new_host) = &new_host {
                value = value.and_then(|v| rewrite_host(&v, new_host));
            }
            match value {
                Some(value) if scheme_diverges || new_host.is_some() => {
                    divergence.fixes.push(crate::report::FixOp::SetString {
                        service: client_service.to_string(),
                        pointer: pointer.clone(),
                        value,
                    });
                }
                Some(_) => {}
                // Reachable only when the URL parses but is not in a
                // form the byte-preserving splice can safely modify —
                // the field itself exists, so say what actually blocks
                // the rewrite.
                None => divergence.problems.push(format!(
                    "{client_field}'s URL is not in a form the byte-preserving rewrite \
                     can safely modify (unusual host spelling, or userinfo) — update it \
                     by hand"
                )),
            }
        }
        TargetLocator::Parts {
            scheme_pointer,
            host_pointer,
            ..
        } => {
            if scheme_diverges {
                divergence.fixes.push(crate::report::FixOp::SetString {
                    service: client_service.to_string(),
                    pointer: scheme_pointer.clone(),
                    value: expected.to_string(),
                });
            }
            if let Some(new_host) = new_host {
                divergence.fixes.push(crate::report::FixOp::SetString {
                    service: client_service.to_string(),
                    pointer: host_pointer.clone(),
                    value: new_host,
                });
            }
        }
    }
    divergence
}

/// `joins.client-transport`: the address divergences [`plan_address`]
/// found (scheme, and on an ACME install the loopback host), plus the
/// CA-trust leg judged here — when the scheme matches but `target`'s
/// material is doctor's self-signed CA rather than a publicly-trusted
/// ACME cert, can this client trust it. Every gap breaks each request to
/// `target`, so all grade `fail` (mirrors `tls.paths`: a definite break,
/// not a hardware-style installed/enabled split).
///
/// Where `tls.stale-ca-pin` removes pins ([`ca_pins_removed`]) the CA leg
/// plans none: that check would remove it next round, and a pin would
/// cut the client off from every service on the wildcard anyway. The
/// break is the target's, so it is reported against the target's
/// `server.tls`, with no fix.
///
/// `ca_cert` is the client schema's CA-trust field as
/// `(pointer, already_present)`.
fn transport_check(
    ctx: &Context,
    client_service: &str,
    client_field: &str,
    target: &ServiceScan,
    address: AddressDivergence,
    ca_cert: (String, bool),
) -> Option<Check> {
    let target_tls = target.server().and_then(|s| s.tls.as_ref());
    let AddressDivergence {
        mut problems,
        mut fixes,
    } = address;

    let (pointer, present) = ca_cert;
    let mut target_suggestion = None;
    if let Some(tls) = target_tls.filter(|_| !target_uses_acme_cert(target) && !present) {
        let field_name = pointer.rsplit('/').next().unwrap_or(pointer.as_str());
        let pki = crate::provision::absolute_pki_dir(&ctx.config_dir);
        let ca_path = rusty_photon_tls::config::ca_cert_path(&pki);
        if ca_pins_removed(ctx) {
            let name = target.entry.name;
            problems.push(format!(
                "{name} serves {}, not the ACME wildcard pair — on an ACME install \
                 {client_service} trusts the platform roots (a {field_name} pin would cut \
                 it off from every service on the wildcard), so it cannot verify {name}",
                tls.cert
            ));
            target_suggestion = Some(format!(
                "point {name}'s server.tls at {} and {} — `doctor --fix` repoints \
                 doctor's own per-service pair, other material is yours to repoint",
                crate::provision::acme_config::acme_cert_path(&pki).display(),
                crate::provision::acme_config::acme_key_path(&pki).display()
            ));
        } else if ca_path.is_file() {
            problems.push(format!(
                "{} serves a self-signed certificate, but {client_field} has \
                 no {field_name} to trust it",
                target.entry.name
            ));
            fixes.push(crate::report::FixOp::SetString {
                service: client_service.to_string(),
                pointer,
                value: ca_path.to_string_lossy().into_owned(),
            });
        } else {
            problems.push(format!(
                "{} serves a self-signed certificate, but {client_field} has \
                 no {field_name} to trust it, and doctor's own CA material \
                 does not exist yet for `--fix` to wire in",
                target.entry.name
            ));
        }
    }

    if problems.is_empty() {
        return None;
    }
    let suggestion = match (target_suggestion, fixes.is_empty()) {
        (Some(target), true) => target,
        (Some(target), false) => {
            format!("run `doctor --fix` to align {client_field}'s address, and {target}")
        }
        (None, true) => {
            format!("fix {client_field} by hand — no machine-applicable fix exists for this yet")
        }
        (None, false) => {
            "run `doctor --fix` to align the client with its target's TLS state".to_string()
        }
    };
    Some(
        Check::fail(
            "joins.client-transport",
            Some(client_service.to_string()),
            format!("{} — every request will fail", problems.join("; ")),
            Some(suggestion),
        )
        .with_fixes(fixes),
    )
}

/// The client-side credential value `{username, password}` — the plaintext
/// observatory credential, when minted. Mirrors
/// `provision::plan_service_client_wiring`'s inline shape.
fn plan_client_auth_value(ctx: &Context) -> Option<serde_json::Value> {
    let password = crate::provision::read_credential(&ctx.config_dir)?;
    Some(serde_json::json!({
        "username": crate::provision::CREDENTIAL_USERNAME,
        "password": password,
    }))
}

/// `joins.client-auth`: does `target` require authentication, and if so,
/// can this client supply a credential that verifies against it. Warn,
/// matching `auth.mismatch`'s severity — a wrong or missing credential
/// 401s every request, but (as with that check) a *present* mismatched
/// credential may be intentional, so only the absent case is fix-eligible.
/// `auth_pointer` is the client's credential field, where the fix writes.
fn credential_check(
    ctx: &Context,
    client_service: &str,
    client_field: &str,
    target: &ServiceScan,
    auth_pointer: &str,
    current: Option<&ClientAuthView>,
) -> Option<Check> {
    let target_auth = target.server().and_then(|s| s.auth.as_ref())?;
    let credential = current.and_then(|c| Some((c.username.as_deref()?, c.password.as_deref()?)));
    match credential {
        None => {
            let fixes = plan_client_auth_value(ctx)
                .map(|value| crate::report::FixOp::SetObject {
                    service: client_service.to_string(),
                    pointer: auth_pointer.to_string(),
                    value,
                })
                .into_iter()
                .collect();
            Some(
                Check::warn(
                    "joins.client-auth",
                    Some(client_service.to_string()),
                    format!(
                        "{} requires authentication, but {client_field} carries no \
                         credential — every request will get 401",
                        target.entry.name
                    ),
                    Some("run `doctor --fix` to wire the observatory credential".to_string()),
                )
                .with_fixes(fixes),
            )
        }
        Some((username, password)) => {
            if username == target_auth.username
                && rp_auth::credentials::verify_password(password, &target_auth.password_hash)
            {
                return None;
            }
            Some(Check::warn(
                "joins.client-auth",
                Some(client_service.to_string()),
                format!(
                    "{client_field}'s credential does not verify against {}'s \
                     server.auth — every request will get 401",
                    target.entry.name
                ),
                Some(
                    "run `doctor auth rotate` to re-align every copy, or fix the pair \
                     by hand"
                        .to_string(),
                ),
            ))
        }
    }
}

fn client_target_joins(ctx: &Context) -> Vec<Check> {
    client_targets(ctx)
        .iter()
        .flat_map(|target| judge_client_target(ctx, target))
        .collect()
}

/// The client-target registry: every URL/CA/auth pointer site the join
/// family judges, in one table — ui-htmx's `rp` and `survey_camera`
/// targets, rp's
/// plate-solver/guider clients plus the generic equipment roster and
/// dialed plugin registrations, the guider's camera and mount,
/// guide-darks' guider, pier-cam's camera and power box, sentinel's watchdog `rp_url`
/// and Alpaca monitors, and the MCP clients' URLs of rp
/// (docs/services/doctor.md §Client-target joins).
fn client_targets(ctx: &Context) -> Vec<ClientTarget> {
    let mut targets = Vec::new();
    targets.extend(ui_htmx_targets(ctx));
    targets.extend(rp_targets(ctx));
    targets.extend(guider_targets(ctx));
    targets.extend(guide_darks_targets(ctx));
    targets.extend(pier_cam_targets(ctx));
    targets.extend(sentinel_targets(ctx));
    targets.extend(mcp_client_targets(ctx));
    targets
}

/// The client credential fields `doctor auth rotate` rewrites, as
/// `(client service, JSON pointer)`.
///
/// Every registry entry with a credential field whose address resolves to
/// a local service. Rotation re-hashes every such service's `server.auth`,
/// so each of these must carry the new plaintext; an address that names no
/// local service is the operator's credential, and is left alone.
#[must_use]
pub fn rotation_credential_pointers(ctx: &Context) -> Vec<(String, String)> {
    client_targets(ctx)
        .into_iter()
        .filter(|t| {
            target_address(t)
                .is_some_and(|(_, host, port)| resolve_join_target(ctx, &host, port).is_some())
        })
        .filter_map(|t| t.auth.map(|auth| (t.client.to_string(), auth.pointer)))
        .collect()
}

/// A local service some client dials that still serves TLS from material
/// other than the ACME wildcard pair, with the clients that dial it.
#[derive(Debug)]
pub struct UnflippedTarget {
    pub service: &'static str,
    /// The `server.tls` paths as the target's config spells them.
    pub cert: String,
    pub key: String,
    pub clients: BTreeSet<&'static str>,
}

/// The targets `joins.client-transport`'s CA leg reports rather than
/// pinning, where `tls.stale-ca-pin` removes pins ([`ca_pins_removed`]).
///
/// Every local service a registry entry resolves to whose `server.tls` is
/// not the wildcard pair, judged by the same certificate classifier as
/// that leg. No client-side value reaches one — a pin cuts the client off
/// from the wildcard-served fleet, and without one the target does not
/// verify — so `tls flip-to-acme` refuses while its staged end state
/// holds one (docs/services/doctor.md §The flip orchestrator). Empty
/// while a staging install's withholding stands: that plan converges
/// nothing, so there is no flip to refuse.
#[must_use]
pub fn unflipped_targets(ctx: &Context) -> Vec<UnflippedTarget> {
    if !ca_pins_removed(ctx) {
        return Vec::new();
    }
    let mut by_name: BTreeMap<&'static str, UnflippedTarget> = BTreeMap::new();
    for t in client_targets(ctx) {
        let Some((_, host, port)) = target_address(&t) else {
            continue;
        };
        let Some(target) = resolve_join_target(ctx, &host, port) else {
            continue;
        };
        if target_uses_acme_cert(target) {
            continue;
        }
        let Some(tls) = target.server().and_then(|s| s.tls.as_ref()) else {
            continue;
        };
        by_name
            .entry(target.entry.name)
            .or_insert_with(|| UnflippedTarget {
                service: target.entry.name,
                cert: tls.cert.clone(),
                key: tls.key.clone(),
                clients: BTreeSet::new(),
            })
            .clients
            .insert(t.client);
    }
    by_name.into_values().collect()
}

/// A registry entry's address as `(scheme, host, port)`; `None` for a
/// URL that does not parse or carries no explicit port.
fn target_address(t: &ClientTarget) -> Option<(String, String, u16)> {
    match &t.locator {
        TargetLocator::Url { url, .. } => parse_target_url(url),
        TargetLocator::Parts {
            scheme, host, port, ..
        } => Some((scheme.clone(), host.clone(), *port)),
    }
}

/// Resolve one registry entry to its target and run the transport and
/// credential checks against it. An address that does not parse, carries
/// no explicit port, or resolves to no unambiguous local service files
/// no verdict — [`resolve_join_target`]'s own contract.
fn judge_client_target(ctx: &Context, t: &ClientTarget) -> Vec<Check> {
    let mut checks = Vec::new();
    let Some((scheme, host, port)) = target_address(t) else {
        return checks;
    };
    let Some(target) = resolve_join_target(ctx, &host, port) else {
        return checks;
    };
    let address = plan_address(
        ctx,
        t.client,
        &t.transport_field,
        &t.locator,
        &scheme,
        &host,
        target,
    );
    checks.extend(transport_check(
        ctx,
        t.client,
        &t.transport_field,
        target,
        address,
        t.ca_cert.clone(),
    ));
    if let Some(auth) = &t.auth {
        checks.extend(credential_check(
            ctx,
            t.client,
            &auth.field,
            target,
            &auth.pointer,
            auth.current.as_ref(),
        ));
    }
    checks
}

/// ui-htmx's `rp` target and its `survey_camera` target, the
/// `sky-survey-camera` instance its survey image is taken with — each
/// carries its address, `auth` and `ca_cert_path`, so both the transport
/// and credential checks are fully fix-eligible.
fn ui_htmx_targets(ctx: &Context) -> Vec<ClientTarget> {
    let Some(ui_scan) = ctx.scan("ui-htmx").filter(|s| ctx.participates(s)) else {
        return Vec::new();
    };
    let Some(ui) = scan::view::<UiHtmxView>(ui_scan).and_then(Result::ok) else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    if let Some((target, url)) = ui.rp.and_then(|t| t.base_url.clone().map(|url| (t, url))) {
        targets.push(ClientTarget {
            client: "ui-htmx",
            transport_field: "rp.base_url".to_string(),
            locator: TargetLocator::Url {
                url,
                pointer: "/rp/base_url".to_string(),
            },
            ca_cert: (
                "/rp/ca_cert_path".to_string(),
                target
                    .ca_cert_path
                    .as_deref()
                    .is_some_and(|p| !p.is_empty()),
            ),
            auth: Some(AuthTarget {
                field: "rp.auth".to_string(),
                pointer: "/rp/auth".to_string(),
                current: target.auth,
            }),
        });
    }
    if let Some((camera, url)) = ui
        .survey_camera
        .and_then(|c| c.url.clone().map(|url| (c, url)))
    {
        targets.push(ClientTarget {
            client: "ui-htmx",
            transport_field: "survey_camera.url".to_string(),
            locator: TargetLocator::Url {
                url,
                pointer: "/survey_camera/url".to_string(),
            },
            ca_cert: (
                "/survey_camera/ca_cert_path".to_string(),
                camera
                    .ca_cert_path
                    .as_deref()
                    .is_some_and(|p| !p.is_empty()),
            ),
            auth: Some(AuthTarget {
                field: "survey_camera.auth".to_string(),
                pointer: "/survey_camera/auth".to_string(),
                current: camera.auth,
            }),
        });
    }
    targets
}

/// rp's plate-solver/guider clients, the generic equipment roster, and
/// the URL of every plugin registration rp dials (an event plugin's
/// `webhook_url`, a tool provider's `mcp_server_url`):
/// `docs/services/doctor.md §Client-target joins`. CA trust is `rp`'s
/// single top-level `ca_cert` field, shared by every target, so the
/// transport check is fully fix-eligible once that field or its
/// provisioning material exists. Every target also carries its own
/// `auth` field (`plate_solver.auth`, `equipment.mount.guiding.auth`,
/// every `equipment.<kind>[].auth` / `equipment.mount.auth`, and
/// `plugins[].auth`), so `joins.client-auth` is fully fix-eligible for
/// all of them, the same "absent gets it, present is operator intent"
/// contract as every other D6a client fix.
fn rp_targets(ctx: &Context) -> Vec<ClientTarget> {
    let Some(rp) = ctx.scan("rp").and_then(|s| scan::view::<RpView>(s)?.ok()) else {
        return Vec::new();
    };
    let ca_cert_present = rp.ca_cert.as_deref().is_some_and(|p| !p.is_empty());
    let mut targets = Vec::new();
    if let Some(url) = rp.mount_guiding_url() {
        targets.push(rp_target(
            "equipment.mount.guiding.url",
            url,
            "/equipment/mount/guiding/url",
            "/equipment/mount/guiding/auth",
            rp.mount_guiding_auth(),
            ca_cert_present,
        ));
    }
    if let Some(ps) = rp.plate_solver.as_ref() {
        if let Some(url) = ps.url.clone() {
            targets.push(rp_target(
                "plate_solver.url",
                url,
                "/plate_solver/url",
                "/plate_solver/auth",
                ps.auth.clone(),
                ca_cert_present,
            ));
        }
    }
    for t in rp
        .equipment_targets()
        .into_iter()
        .chain(rp.plugin_targets())
    {
        targets.push(ClientTarget {
            client: "rp",
            transport_field: t.field.clone(),
            locator: TargetLocator::Url {
                url: t.url,
                pointer: t.url_pointer,
            },
            ca_cert: ("/ca_cert".to_string(), ca_cert_present),
            auth: Some(AuthTarget {
                field: t.field,
                pointer: t.auth_pointer,
                current: t.auth,
            }),
        });
    }
    targets
}

/// One hand-typed rp target (the guider, the plate solver): pointers are
/// static literals, and the credential check shares the transport
/// field's display name. Pointers are never derived from `field`: it is
/// a dotted string for display only, and `.` → `/` naive substitution
/// would mis-segment a pointer whenever a raw `/` or `~` appears inside
/// a path component — the generic roster's [`scan::RpClientTarget`]
/// pointers arrive pre-escaped for the same reason.
fn rp_target(
    field: &str,
    url: String,
    url_pointer: &str,
    auth_pointer: &str,
    auth: Option<ClientAuthView>,
    ca_cert_present: bool,
) -> ClientTarget {
    ClientTarget {
        client: "rp",
        transport_field: field.to_string(),
        locator: TargetLocator::Url {
            url,
            pointer: url_pointer.to_string(),
        },
        ca_cert: ("/ca_cert".to_string(), ca_cert_present),
        auth: Some(AuthTarget {
            field: field.to_string(),
            pointer: auth_pointer.to_string(),
            current: auth,
        }),
    }
}

/// The guider's two device clients, `devices.camera` and `devices.mount`
/// (docs/services/guider.md § Devices and connections): each an
/// `alpaca_url` with its own `auth`, and both trusting the guider's single
/// top-level `ca_cert`, the shape rp's equipment roster has. Both checks
/// are fully fix-eligible, with the same "absent gets it, present is
/// operator intent" contract as rp's targets.
fn guider_targets(ctx: &Context) -> Vec<ClientTarget> {
    let Some(guider) = ctx
        .scan("guider")
        .and_then(|s| scan::view::<scan::GuiderView>(s)?.ok())
    else {
        return Vec::new();
    };
    let ca_cert_present = guider.ca_cert.as_deref().is_some_and(|p| !p.is_empty());
    let Some(devices) = guider.devices else {
        return Vec::new();
    };
    [("camera", devices.camera), ("mount", devices.mount)]
        .into_iter()
        .filter_map(|(kind, device)| {
            let device = device?;
            let url = device.alpaca_url?;
            let field = format!("devices.{kind}.alpaca_url");
            Some(ClientTarget {
                client: "guider",
                transport_field: field.clone(),
                locator: TargetLocator::Url {
                    url,
                    pointer: format!("/devices/{kind}/alpaca_url"),
                },
                ca_cert: ("/ca_cert".to_string(), ca_cert_present),
                auth: Some(AuthTarget {
                    field,
                    pointer: format!("/devices/{kind}/auth"),
                    current: device.auth,
                }),
            })
        })
        .collect()
}

/// guide-darks' client of the guider, `guider.url` with its own
/// `guider.auth` (docs/services/guide-darks.md § Configuration), trusting
/// the provider's single top-level `ca_cert`, which its client of rp
/// trusts too. Both checks are fully fix-eligible, with the same "absent
/// gets it, present is operator intent" contract as rp's client of the
/// guider. Its `mcp_server_url` is an MCP client's URL of rp, joined with
/// the others ([`mcp_client_targets`]).
fn guide_darks_targets(ctx: &Context) -> Vec<ClientTarget> {
    let Some(view) = ctx
        .scan("guide-darks")
        .and_then(|s| scan::view::<scan::GuideDarksView>(s)?.ok())
    else {
        return Vec::new();
    };
    let ca_cert_present = view.ca_cert.as_deref().is_some_and(|p| !p.is_empty());
    let Some(guider) = view.guider else {
        return Vec::new();
    };
    let Some(url) = guider.url else {
        return Vec::new();
    };
    vec![ClientTarget {
        client: "guide-darks",
        transport_field: "guider.url".to_string(),
        locator: TargetLocator::Url {
            url,
            pointer: "/guider/url".to_string(),
        },
        ca_cert: ("/ca_cert".to_string(), ca_cert_present),
        auth: Some(AuthTarget {
            field: "guider.url".to_string(),
            pointer: "/guider/auth".to_string(),
            current: guider.auth,
        }),
    }]
}

fn pier_cam_view(ctx: &Context) -> Option<scan::PierCamView> {
    ctx.scan("pier-cam")
        .and_then(|s| scan::view::<scan::PierCamView>(s)?.ok())
}

/// pier-cam's clients of its camera and of its power box,
/// `camera.alpaca_url` and `power.alpaca_url`, each with its own `auth`
/// (docs/services/pier-cam.md § Configuration), both trusting the service's
/// single top-level `ca_cert`. Both checks are fully fix-eligible, with the
/// same "absent gets it, present is operator intent" contract as the
/// guider's devices.
fn pier_cam_targets(ctx: &Context) -> Vec<ClientTarget> {
    let Some(view) = pier_cam_view(ctx) else {
        return Vec::new();
    };
    let ca_cert_present = view.ca_cert.as_deref().is_some_and(|p| !p.is_empty());
    [("camera", view.camera), ("power", view.power)]
        .into_iter()
        .filter_map(|(block, device)| {
            let device = device?;
            let url = device.alpaca_url?;
            let field = format!("{block}.alpaca_url");
            Some(ClientTarget {
                client: "pier-cam",
                transport_field: field.clone(),
                locator: TargetLocator::Url {
                    url,
                    pointer: format!("/{block}/alpaca_url"),
                },
                ca_cert: ("/ca_cert".to_string(), ca_cert_present),
                auth: Some(AuthTarget {
                    field,
                    pointer: format!("/{block}/auth"),
                    current: device.auth,
                }),
            })
        })
        .collect()
}

/// `joins.pier-cam-shared`: another client's config reaches into what
/// pier-cam holds alone (docs/services/pier-cam.md § Architecture).
///
/// rp's power map lists the output pier-cam switches, so each would switch
/// it under the other; or rp or the guider uses a camera on the driver
/// service pier-cam restarts. Without a `power` block pier-cam switches
/// nothing and restarts nothing, and there is nothing to share.
fn pier_cam_shared_join(ctx: &Context) -> Vec<Check> {
    let Some(view) = pier_cam_view(ctx) else {
        return Vec::new();
    };
    let Some((number, power_url, output)) = view.power.as_ref().and_then(|power| {
        Some((
            power.device_number,
            power.alpaca_url.as_deref()?,
            power.output.as_deref()?,
        ))
    }) else {
        return Vec::new();
    };
    let equipment = ctx
        .scan("rp")
        .and_then(|s| scan::view::<RpView>(s)?.ok())
        .and_then(|rp| rp.equipment)
        .unwrap_or_default();
    let mut checks: Vec<Check> = roster(&equipment, "switches")
        .iter()
        .filter(|entry| {
            let entry_number = entry
                .get("device_number")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or_default();
            entry_number == number
                && entry_url(entry).is_some_and(|url| same_server(ctx, url, power_url))
        })
        .flat_map(|entry| roster(entry, "outputs"))
        .filter(|mapped| mapped.get("name").and_then(serde_json::Value::as_str) == Some(output))
        .map(|mapped| shared_output(output, mapped))
        .collect();
    if let Some(camera_url) = view.camera.as_ref().and_then(|c| c.alpaca_url.as_deref()) {
        checks.extend(shared_service(ctx, &equipment, camera_url));
    }
    checks
}

/// The entries of the array at `key` of `value`; none when it has no such
/// array.
fn roster<'a>(value: &'a serde_json::Value, key: &str) -> &'a [serde_json::Value] {
    value
        .get(key)
        .and_then(serde_json::Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// A roster entry's `alpaca_url`.
fn entry_url(entry: &serde_json::Value) -> Option<&str> {
    entry.get("alpaca_url")?.as_str()
}

/// pier-cam's `output` is `mapped` in rp's power map too.
fn shared_output(output: &str, mapped: &serde_json::Value) -> Check {
    let protected = mapped.get("protected").and_then(serde_json::Value::as_str);
    let (detail, suggestion) = protected.map_or_else(
        || {
            (
                format!(
                    "power.output names {output:?}, which rp's power map lists too \u{2014} rp's \
                     power_down cuts the camera in the middle of pier-cam's night"
                ),
                "remove the output from rp's equipment.switches[].outputs, and the camera from \
                 its roster",
            )
        },
        |reason| {
            (
                format!(
                    "power.output names {output:?}, which rp's power map marks protected \
                     ({reason}) \u{2014} pier-cam switches it off every day"
                ),
                "name the output that feeds the camera and nothing else in power.output",
            )
        },
    );
    Check::warn(
        "joins.pier-cam-shared",
        Some("pier-cam".to_string()),
        detail,
        Some(suggestion.to_string()),
    )
}

/// Every camera of rp's roster (`equipment`) and the guider's own that is
/// on the driver service at `camera_url`, which pier-cam restarts.
fn shared_service(ctx: &Context, equipment: &serde_json::Value, camera_url: &str) -> Option<Check> {
    let guider = ctx
        .scan("guider")
        .and_then(|s| scan::view::<scan::GuiderView>(s)?.ok())
        .and_then(|guider| guider.devices?.camera?.alpaca_url)
        .map(|url| ("the guider's devices.camera".to_string(), url));
    let on_service = roster(equipment, "cameras")
        .iter()
        .filter_map(|entry| {
            let id = entry.get("id").and_then(serde_json::Value::as_str);
            Some((
                format!("rp's camera {:?}", id.unwrap_or_default()),
                entry_url(entry)?.to_string(),
            ))
        })
        .chain(guider)
        .filter(|(_, url)| same_server(ctx, url, camera_url))
        .map(|(who, _)| who)
        .collect::<Vec<_>>();
    if on_service.is_empty() {
        return None;
    }
    Some(Check::warn(
        "joins.pier-cam-shared",
        Some("pier-cam".to_string()),
        format!(
            "{} is on the driver service of pier-cam's camera ({camera_url}), which pier-cam \
             restarts when it powers the camera up",
            on_service.join(" and ")
        ),
        Some(
            "take the camera out of the other client's config when it is pier-cam's own, or \
             serve it from another driver service"
                .to_string(),
        ),
    ))
}

/// Whether two URLs name one server: both resolve to the same catalog
/// service ([`resolve_join_target`]), or their hosts, without regard to
/// case, and their effective ports are the same.
fn same_server(ctx: &Context, a: &str, b: &str) -> bool {
    let service = |url: &str| {
        let (_, host, port) = parse_target_url(url)?;
        Some(resolve_join_target(ctx, &host, port)?.entry.name)
    };
    if let (Some(a), Some(b)) = (service(a), service(b)) {
        return a == b;
    }
    let address = |url: &str| {
        let url = reqwest::Url::parse(url).ok()?;
        Some((
            url.host_str()?.to_ascii_lowercase(),
            url.port_or_known_default()?,
        ))
    };
    address(a).is_some_and(|a| address(b) == Some(a))
}

/// sentinel's other client targets: the operation watchdog's `rp_url`
/// (scheme, host and CA trust only — its credential is the shared
/// `service_auth` pair, already covered by `auth.mismatch`) and each
/// Alpaca monitor (scheme, host, CA trust, plus its own `auth`, which
/// `auth.mismatch` does not see). Every one of them trusts sentinel's
/// single top-level `ca_cert`, so every entry carries the same pointer —
/// the same shape rp's targets share.
fn sentinel_targets(ctx: &Context) -> Vec<ClientTarget> {
    let Some(sentinel) = ctx
        .scan("sentinel")
        .and_then(|s| scan::view::<SentinelView>(s)?.ok())
    else {
        return Vec::new();
    };
    let ca_cert_present = sentinel.ca_cert.as_deref().is_some_and(|p| !p.is_empty());
    let mut targets = Vec::new();
    if let Some(rp_url) = sentinel
        .operation_watchdog
        .as_ref()
        .and_then(|w| w.rp_url.clone())
    {
        targets.push(ClientTarget {
            client: "sentinel",
            transport_field: "operation_watchdog.rp_url".to_string(),
            locator: TargetLocator::Url {
                url: rp_url,
                pointer: "/operation_watchdog/rp_url".to_string(),
            },
            ca_cert: ("/ca_cert".to_string(), ca_cert_present),
            auth: None,
        });
    }
    for (idx, monitor) in sentinel.monitors.iter().enumerate() {
        // No per-monitor ca_cert_path: every monitor trusts sentinel's
        // single top-level `ca_cert`, so that is the field this join
        // reports and fixes.
        targets.push(ClientTarget {
            client: "sentinel",
            transport_field: format!("monitors[{idx}].scheme"),
            locator: TargetLocator::Parts {
                scheme: monitor.scheme.clone(),
                host: monitor.host.clone(),
                port: monitor.port,
                scheme_pointer: format!("/monitors/{idx}/scheme"),
                host_pointer: format!("/monitors/{idx}/host"),
                host_field: format!("monitors[{idx}].host"),
            },
            ca_cert: ("/ca_cert".to_string(), ca_cert_present),
            auth: Some(AuthTarget {
                field: format!("monitors[{idx}].auth"),
                pointer: format!("/monitors/{idx}/auth"),
                current: monitor.auth.clone(),
            }),
        });
    }
    targets
}

/// The MCP clients' URLs of rp — planetarium-bridge's `rp.mcp_server_url`,
/// the `mcp_server_url` of session-runner, calibrator-flats, focus-model,
/// guide-darks, exposure-model and polar-align, and session-runner's
/// `events_url` when set — read at
/// the pointers [`crate::provision::rp_url_fields`] derives from
/// `CLIENT_WIRING`, so the `ca_cert` this join fixes is the one the
/// provisioning pass writes. Each carries no per-target credential: the
/// shared `service_auth` pair beside it is the provisioning pass's to
/// write, and `rp-mcp-client` presents it only once the URL is https.
fn mcp_client_targets(ctx: &Context) -> Vec<ClientTarget> {
    crate::provision::rp_url_fields()
        .into_iter()
        .filter_map(|f| {
            let value = ctx.scan(f.service)?.value()?;
            let url = value.pointer(&f.url_pointer)?.as_str()?.to_string();
            let ca_cert_present = value
                .pointer(&f.ca_cert_pointer)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|p| !p.is_empty());
            Some(ClientTarget {
                client: f.service,
                transport_field: f.field,
                locator: TargetLocator::Url {
                    url,
                    pointer: f.url_pointer,
                },
                ca_cert: (f.ca_cert_pointer, ca_cert_present),
                auth: None,
            })
        })
        .collect()
}

// ---- The fake-mount hazard (planetarium-bridge.md § Doctor integration) ----

/// `joins.fake-mount`, the static leg: rp's `equipment.mount.alpaca_url`
/// resolves — by the same host + port join every client-target check
/// uses ([`resolve_join_target`]) — to the installed planetarium-bridge.
/// The bridge is a virtual target-entry device: wiring it in as rp's real
/// mount would defeat every motion safeguard rp believes it has (slews
/// that "just succeed", a mount that is never parked, never at limits),
/// so this is a hard failure, not a warning. A host name that join does
/// not resolve is the aggregation probe's `UniqueID` leg
/// (`crate::aggregate`).
fn fake_mount_join(ctx: &Context) -> Vec<Check> {
    let Some(rp) = ctx.scan("rp").and_then(|s| scan::view::<RpView>(s)?.ok()) else {
        return Vec::new();
    };
    let Some(url) = rp.mount_alpaca_url() else {
        return Vec::new();
    };
    let Some((_, host, port)) = parse_target_url(&url) else {
        return Vec::new();
    };
    let Some(target) = resolve_join_target(ctx, &host, port) else {
        return Vec::new();
    };
    if target.entry.name != "planetarium-bridge" {
        return Vec::new();
    }
    vec![Check::fail(
        "joins.fake-mount",
        Some("rp".to_string()),
        format!(
            "equipment.mount.alpaca_url ({url}) points at planetarium-bridge — a virtual \
             target-entry device, not a mount; slews against it \"just succeed\" without \
             moving anything, so every motion safeguard rp relies on (park, limits, slew \
             completion) is fiction"
        ),
        Some(
            "point equipment.mount.alpaca_url at the real mount driver; planetarium apps \
             connect to the bridge, rp never does"
                .to_string(),
        ),
    )]
}

// ---- ACME convergence (docs/services/doctor.md §ACME convergence) ----
//
// Once acme.json exists the install's declared state is ACME: every
// service serves the shared wildcard pair, clients trust the platform
// roots, sentinel probes and rp advertises public `<svc>.<domain>` names,
// and those names resolve on the box. These checks grade what still
// diverges from that state and plan fixes only where the divergent value
// is provably doctor's own material — everything else is reported with
// the derivable value and left to the operator.

/// The staging downgrade, appended to a divergence detail when `acme.json`
/// declares the staging endpoint: the break is still reported, but the
/// check grades `warn` and plans no fix — doctor never converges a fleet
/// onto a publicly-untrusted certificate.
const STAGING_CLAUSE: &str = "; acme.json declares the staging endpoint, so `doctor --fix` \
     will not converge the fleet onto a publicly-untrusted certificate — rehearse in a \
     scratch --config-dir, or reissue against production";

/// The suggestion for a staging install's withheld fixes.
const STAGING_SUGGESTION: &str =
    "reissue against the production endpoint, then re-run `doctor --fix`";

/// Whether the staging withholding applies.
///
/// True when the install declares the staging endpoint and nothing
/// overrode it. The convergence and join checks consult this instead of
/// `acme.staging` directly so that `tls flip-to-acme --allow-staging`'s
/// contexts — the one deliberate exception — plan their fixes.
const fn staging_withheld(ctx: &Context, acme: &AcmeConfig) -> bool {
    acme.staging && !ctx.converge_staging
}

/// Whether the install has flipped far enough that self-signed material
/// and the CA pins trusting it are stale: `acme.json` reads and the
/// wildcard pair exists. `tls.stale-selfsigned-pointer` and
/// `tls.stale-ca-pin` judge only then.
fn stale_material_judged(ctx: &Context) -> bool {
    crate::provision::active_acme_config(&ctx.config_dir).is_some()
        && crate::provision::acme_tls_block_value(&ctx.config_dir).is_some()
}

/// Whether `tls.stale-ca-pin` removes doctor's pins: CA pins are stale
/// ([`stale_material_judged`]) and no staging withholding stands.
///
/// `joins.client-transport`'s CA leg plans no pin exactly then — the two
/// must share this gate, or one check's fix is the other's next
/// divergence and every fix round undoes the last. While the withholding
/// stands the fleet stays self-signed, and a pin is what its clients need.
fn ca_pins_removed(ctx: &Context) -> bool {
    stale_material_judged(ctx)
        && !crate::provision::active_acme_config(&ctx.config_dir)
            .is_some_and(|acme| staging_withheld(ctx, &acme))
}

/// The check families whose fixes constitute the flip orchestrator's op
/// plan (docs/services/doctor.md §The flip orchestrator).
///
/// The client-target joins (the host/scheme/CA/credential rewrites) plus
/// the ACME convergence family. General repair stays `--fix`'s.
#[must_use]
pub fn flip_convergence(ctx: &Context) -> Vec<Check> {
    let mut checks = client_target_joins(ctx);
    checks.extend(acme_convergence(ctx));
    checks
}

fn acme_convergence(ctx: &Context) -> Vec<Check> {
    let Some(acme) = crate::provision::active_acme_config(&ctx.config_dir) else {
        return Vec::new();
    };
    let mut checks = Vec::new();
    // The stale-material checks wait for the wildcard pair: without it
    // the fleet is in renewal-recovery territory (`tls.absent` points at
    // `doctor tls renew`), and the still-serving self-signed material —
    // CA pins included — is all that keeps the install talking.
    if stale_material_judged(ctx) {
        checks.extend(stale_selfsigned_pointers(ctx, &acme));
        checks.extend(stale_ca_pins(ctx, &acme));
    }
    checks.extend(sentinel_probe_domain(ctx, &acme));
    checks.extend(advertised_urls(ctx, &acme));
    checks
}

/// `tls.stale-selfsigned-pointer`: a `server.tls` block still points at
/// material other than the wildcard pair the install serves. Doctor's
/// own per-service pair — matched by the exact path strings
/// `tls_block_value` writes — is fix-eligible: the block's `cert`/`key`
/// are rewritten onto the wildcard pair as plain string sets, so the
/// create-if-absent `SetObject` contract stays untouched. A hand-placed
/// path is operator intent: reported with the derivable paths, never
/// rewritten — doctor cannot know it is not valid for the public name.
fn stale_selfsigned_pointers(ctx: &Context, acme: &AcmeConfig) -> Vec<Check> {
    let pki = crate::provision::absolute_pki_dir(&ctx.config_dir);
    let wildcard_cert = crate::provision::acme_config::acme_cert_path(&pki);
    let wildcard_key = crate::provision::acme_config::acme_key_path(&pki);
    let mut checks = Vec::new();
    for scan in ctx.scans.iter().filter(|s| ctx.participates(s)) {
        let Some(tls) = scan.server().and_then(|s| s.tls.as_ref()) else {
            continue;
        };
        // Converged means exactly the pki tree's pair — by path, not by
        // the `acme-cert.pem` file-name convention the trust-model
        // classifiers use: a same-named copy elsewhere is one renewal
        // never rewrites, so it quietly ages out and belongs in the
        // hand-placed arm below.
        if tls.resolved_cert_path() == wildcard_cert && tls.resolved_key_path() == wildcard_key {
            continue; // on the wildcard pair — the flip's end state
        }
        let name = scan.entry.name;
        // Provenance: doctor's own material is the exact path
        // strings it writes — `tls_block_value`'s absolute pair.
        let own = crate::provision::tls_block_value(&ctx.config_dir, name);
        let doctor_pair = own.get("cert").and_then(serde_json::Value::as_str)
            == Some(tls.cert.as_str())
            && own.get("key").and_then(serde_json::Value::as_str) == Some(tls.key.as_str());
        let check = if !doctor_pair {
            Check::warn(
                "tls.stale-selfsigned-pointer",
                Some(svc(scan)),
                format!(
                    "{name}'s server.tls points at {}, not the ACME wildcard pair this \
                     install serves — hand-placed material is operator intent, but the \
                     flipped fleet's clients verify against the platform roots and \
                     dial {name}.{}",
                    tls.cert, acme.domain
                ),
                Some(format!(
                    "point server.tls at {} and {} yourself if the material is stale, \
                     or leave it if it is deliberately valid for that name",
                    wildcard_cert.display(),
                    wildcard_key.display()
                )),
            )
        } else if staging_withheld(ctx, acme) {
            Check::warn(
                "tls.stale-selfsigned-pointer",
                Some(svc(scan)),
                format!(
                    "{name}'s server.tls still points at the doctor-issued self-signed \
                     pair ({}) while the ACME wildcard pair exists{STAGING_CLAUSE}",
                    tls.cert
                ),
                Some(STAGING_SUGGESTION.to_string()),
            )
        } else {
            Check::fail(
                "tls.stale-selfsigned-pointer",
                Some(svc(scan)),
                format!(
                    "{name}'s server.tls still points at the doctor-issued self-signed \
                     pair ({}) while the ACME wildcard pair exists — the flipped \
                     fleet's clients trust the platform roots and reject a \
                     self-signed handshake",
                    tls.cert
                ),
                Some(
                    "run `doctor --fix` to repoint server.tls at the wildcard pair \
                     (the service picks it up at next restart)"
                        .to_string(),
                ),
            )
            .with_fixes(vec![
                crate::report::FixOp::SetString {
                    service: name.to_string(),
                    pointer: "/server/tls/cert".to_string(),
                    value: wildcard_cert.to_string_lossy().into_owned(),
                },
                crate::report::FixOp::SetString {
                    service: name.to_string(),
                    pointer: "/server/tls/key".to_string(),
                    value: wildcard_key.to_string_lossy().into_owned(),
                },
            ])
        };
        checks.push(check);
    }
    checks
}

/// One set CA-trust field: where it lives and what it holds.
struct CaPin {
    client: &'static str,
    /// Dotted display name (`ca_cert`, `rp.ca_cert`, `rp.ca_cert_path`).
    field: String,
    /// Already-escaped JSON pointer, for the `remove-key` fix.
    pointer: String,
    value: String,
}

/// Every set CA-trust field doctor knows: the `CLIENT_WIRING` services'
/// `ca_cert` (the exact fields the provisioning pass wires, so writer
/// and check share one table) plus ui-htmx's per-target `ca_cert_path`s.
fn set_ca_pins(ctx: &Context) -> Vec<CaPin> {
    let mut pins = Vec::new();
    for (service, pointer) in crate::provision::ca_cert_pointers() {
        let Some(scan) = ctx.scan(service).filter(|s| ctx.participates(s)) else {
            continue;
        };
        let Some(pin) = scan
            .value()
            .and_then(|v| v.pointer(&pointer))
            .and_then(serde_json::Value::as_str)
            .filter(|p| !p.is_empty())
        else {
            continue;
        };
        pins.push(CaPin {
            client: service,
            field: pointer.trim_start_matches('/').replace('/', "."),
            value: pin.to_string(),
            pointer,
        });
    }
    let ui = ctx
        .scan("ui-htmx")
        .filter(|s| ctx.participates(s))
        .and_then(|s| scan::view::<UiHtmxView>(s)?.ok());
    let Some(ui) = ui else {
        return pins;
    };
    let targets = [
        ("rp", ui.rp.and_then(|t| t.ca_cert_path)),
        (
            "survey_camera",
            ui.survey_camera.and_then(|c| c.ca_cert_path),
        ),
    ];
    for (block, pin) in targets {
        if let Some(pin) = pin.filter(|p| !p.is_empty()) {
            pins.push(CaPin {
                client: "ui-htmx",
                field: format!("{block}.ca_cert_path"),
                pointer: format!("/{block}/ca_cert_path"),
                value: pin,
            });
        }
    }
    pins
}

/// `tls.stale-ca-pin`: a set CA-trust field on an ACME install. The pin
/// replaces the platform trust roots (`tls_certs_only`), so the client
/// rejects the publicly-trusted wildcard whatever the pin points at.
/// Only the doctor-written `pki/ca.pem` path is fix-eligible
/// (`remove-key`); a foreign pin may be a deliberate private-CA trust
/// and is reported suggestion-only.
fn stale_ca_pins(ctx: &Context, acme: &AcmeConfig) -> Vec<Check> {
    let doctor_ca = rusty_photon_tls::config::ca_cert_path(&crate::provision::absolute_pki_dir(
        &ctx.config_dir,
    ))
    .to_string_lossy()
    .into_owned();
    set_ca_pins(ctx)
        .into_iter()
        .map(|pin| {
            let CaPin {
                client,
                field,
                pointer,
                value,
            } = pin;
            let doctor_pin = value == doctor_ca;
            let mut detail = if doctor_pin {
                format!(
                    "{field} still pins doctor's self-signed CA ({value}) on an ACME \
                     install — the pin replaces the platform trust roots, so {client} \
                     rejects the publicly-trusted wildcard the fleet serves"
                )
            } else {
                format!(
                    "{field} pins {value} on an ACME install — the pin replaces the \
                     platform trust roots, so {client} cannot verify the \
                     publicly-trusted wildcard the fleet serves"
                )
            };
            let withheld = staging_withheld(ctx, acme);
            if withheld {
                detail.push_str(STAGING_CLAUSE);
            }
            let suggestion = if !doctor_pin {
                format!(
                    "remove {field} yourself if the pin is stale, or keep it if this \
                     client deliberately trusts a private CA"
                )
            } else if withheld {
                STAGING_SUGGESTION.to_string()
            } else {
                "run `doctor --fix` to remove the stale pin — the client then \
                 verifies against the platform trust store"
                    .to_string()
            };
            let check = if withheld {
                Check::warn(
                    "tls.stale-ca-pin",
                    Some(client.to_string()),
                    detail,
                    Some(suggestion),
                )
            } else {
                Check::fail(
                    "tls.stale-ca-pin",
                    Some(client.to_string()),
                    detail,
                    Some(suggestion),
                )
            };
            if doctor_pin && !withheld {
                check.with_fixes(vec![crate::report::FixOp::RemoveKey {
                    service: client.to_string(),
                    pointer,
                }])
            } else {
                check
            }
        })
        .collect()
}

/// `sentinel.probe-domain`: absent while the install is ACME — the
/// supervision probes then dial bind-derived hosts the wildcard's only
/// SAN `*.<domain>` can never match. The fix writes `acme.json`'s
/// `domain`, the identical value the aggregation probes derive; a
/// present value is operator intent and is left alone.
fn sentinel_probe_domain(ctx: &Context, acme: &AcmeConfig) -> Vec<Check> {
    let Some(scan) = ctx.scan("sentinel").filter(|s| ctx.participates(s)) else {
        return Vec::new();
    };
    if scan.value().is_none() {
        // Absent, unreadable, or invalid file: the read-level checks own
        // that diagnosis, and there is nothing to write into.
        return Vec::new();
    }
    let Some(view) = scan::view::<SentinelView>(scan).and_then(Result::ok) else {
        // config.known-blocks owns the diagnosis.
        return Vec::new();
    };
    if view.probe_domain.as_deref().is_some_and(|d| !d.is_empty()) {
        return Vec::new();
    }
    let domain = &acme.domain;
    let mut detail = format!(
        "sentinel has no probe_domain — on an ACME install its supervision probes \
         must dial <service>.{domain} names (the wildcard's only SAN is \
         *.{domain}), so probes against TLS-serving services fail hostname \
         verification"
    );
    if staging_withheld(ctx, acme) {
        detail.push_str(STAGING_CLAUSE);
        return vec![Check::warn(
            "sentinel.probe-domain",
            Some("sentinel".to_string()),
            detail,
            Some(STAGING_SUGGESTION.to_string()),
        )];
    }
    vec![Check::warn(
        "sentinel.probe-domain",
        Some("sentinel".to_string()),
        detail,
        Some(format!(
            "run `doctor --fix` to write probe_domain = {domain} (sentinel picks it \
             up at next restart)"
        )),
    )
    .with_fixes(vec![crate::report::FixOp::SetString {
        service: "sentinel".to_string(),
        pointer: "/probe_domain".to_string(),
        value: domain.clone(),
    }])]
}

/// `server.advertised-url`: an advertising-class service — rp, and the
/// tool providers rp dials — has no `server.advertised_url` while the
/// install is ACME. Its MCP `Host` allowlist then holds only the
/// bind-derived names, which the wildcard certificate can never match, so
/// a client dialing the public name is answered 403; for a provider that
/// client is rp, which then does not start. The fix writes the service's
/// public name; with no `server` key at all the check still reports, and
/// the `--fix` fixpoint loop converges it one round after `tls.absent`'s
/// fix creates the block. One row per service.
fn advertised_urls(ctx: &Context, acme: &AcmeConfig) -> Vec<Check> {
    ctx.scans
        .iter()
        .filter(|scan| scan.entry.class == ServerClass::Advertising && ctx.participates(scan))
        .filter_map(|scan| advertised_url(ctx, acme, scan))
        .collect()
}

fn advertised_url(ctx: &Context, acme: &AcmeConfig, scan: &ServiceScan) -> Option<Check> {
    scan.value()?;
    let writable = match &scan.server {
        ServerBlock::Parsed { advertised_url, .. } => {
            if advertised_url.is_some() {
                // Present is operator intent — nothing to converge.
                return None;
            }
            true
        }
        // The service applies its defaults, so the derivable URL carries
        // the catalog port. Fix ops never create intermediate structure,
        // so the write waits for a server block — which the same `--fix`
        // run's TLS fix creates, converging this one round later.
        ServerBlock::BlockAbsent => false,
        // config.server-shape / config.checks-skipped own these.
        ServerBlock::Invalid(_) | ServerBlock::FileAbsent => return None,
    };
    let name = scan.entry.name;
    let url = format!("https://{name}.{}:{}", acme.domain, scan.effective_port());
    let consequence = if name == "rp" {
        "a client dialing the public name is refused"
    } else {
        "rp, which dials it by that name at startup, is refused and does not start"
    };
    let mut detail = format!(
        "{name} has no server.advertised_url — its MCP Host allowlist then holds only \
         the bind-derived names, which the ACME wildcard certificate can never \
         match, so {consequence}; this install's derivable value is {url}"
    );
    if staging_withheld(ctx, acme) {
        detail.push_str(STAGING_CLAUSE);
        return Some(Check::warn(
            "server.advertised-url",
            Some(name.to_string()),
            detail,
            Some(STAGING_SUGGESTION.to_string()),
        ));
    }
    let (suggestion, fixes) = if writable {
        (
            format!(
                "run `doctor --fix` to write server.advertised_url ({name} picks it up \
                 at next restart)"
            ),
            vec![crate::report::FixOp::SetString {
                service: name.to_string(),
                pointer: "/server/advertised_url".to_string(),
                value: url,
            }],
        )
    } else {
        (
            "run `doctor --fix` — the write lands once a server block exists (the \
             same run's TLS fix creates one while the wildcard pair is on disk)"
                .to_string(),
            Vec::new(),
        )
    };
    Some(
        Check::warn(
            "server.advertised-url",
            Some(name.to_string()),
            detail,
            Some(suggestion),
        )
        .with_fixes(fixes),
    )
}

/// `dns.unresolvable`: every participating service's derived
/// `<svc>.<domain>` name must resolve on this box — every client and
/// probe dials those names once the fleet converges. Report-only:
/// `/etc/hosts` is outside doctor's write surface, so the suggestion
/// carries the exact loopback line to paste (public DNS alone would
/// make on-box traffic depend on the WAN link and the DHCP lease —
/// tenets 1 and 2).
///
/// Not part of [`run_all`]: like the aggregation probes, this runs only
/// on the final report (`lib.rs` appends it) — it plans no fixes, and
/// resolving through a slow or misconfigured resolver on every `--fix`
/// fixpoint round would multiply that resolver's timeouts for nothing.
/// Resolvability comes from staged `facts.dns` when the scenario has a
/// DNS story, from the system resolver on a real (`probe_dns`) run,
/// and from neither under a mock without a `dns` object — the check is
/// then skipped, never resolved underneath a staged scenario.
pub(crate) fn dns_resolution(ctx: &Context) -> Vec<Check> {
    // Cap for the detail's name listing, the way `relative_names` caps;
    // the suggestion's hosts line is the deliverable and stays complete.
    const SHOWN: usize = 5;
    let Some(acme) = crate::provision::active_acme_config(&ctx.config_dir) else {
        return Vec::new();
    };
    let dns = match (&ctx.facts.dns, ctx.facts.probe_dns) {
        (Some(staged), _) => staged.clone(),
        (None, true) => gather_dns(ctx, &acme.domain, resolve_all_on_host),
        (None, false) => return Vec::new(),
    };
    let names: Vec<String> = ctx
        .scans
        .iter()
        .filter(|s| ctx.participates(s))
        .map(|s| format!("{}.{}", s.entry.name, acme.domain))
        .collect();
    if names.is_empty() {
        return Vec::new();
    }
    let unresolvable: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|name| !dns.resolves(name))
        .collect();
    if unresolvable.is_empty() {
        return vec![Check::ok(
            "dns.unresolvable",
            None,
            format!(
                "all {} derived <service>.{} names resolve on this host",
                names.len(),
                acme.domain
            ),
        )];
    }
    let mut listed: Vec<String> = unresolvable
        .iter()
        .take(SHOWN)
        .map(|name| (*name).to_string())
        .collect();
    let more = unresolvable.len().saturating_sub(SHOWN);
    if more > 0 {
        listed.push(format!("and {more} more"));
    }
    let hosts_file = match ctx.facts.platform {
        Platform::Windows => r"%SystemRoot%\System32\drivers\etc\hosts",
        Platform::Linux | Platform::Macos => "/etc/hosts",
    };
    let mut detail = format!(
        "{} of the {} derived <service>.{} public names do not resolve on this \
         host ({}) — every client and probe dialing them fails before TLS even \
         starts",
        unresolvable.len(),
        names.len(),
        acme.domain,
        listed.join(", ")
    );
    let suggestion = format!(
        "add the loopback entries to {hosts_file} — public DNS alone would make \
         on-box traffic depend on the WAN link and the DHCP lease: \
         `127.0.0.1 {}`",
        unresolvable.join(" ")
    );
    if staging_withheld(ctx, &acme) {
        detail.push_str(
            "; acme.json declares the staging endpoint, so this is graded \
             as rehearsal state",
        );
        return vec![Check::warn(
            "dns.unresolvable",
            None,
            detail,
            Some(suggestion),
        )];
    }
    vec![Check::fail(
        "dns.unresolvable",
        None,
        detail,
        Some(suggestion),
    )]
}

/// Derive and resolve the participating services' public names — the
/// resolving half of `dns.unresolvable`, run once per real run, on the
/// final report only. `resolve_all` maps the derived names to the
/// subset that resolves; it is injected so tests never resolve real
/// names — the binary passes [`resolve_all_on_host`].
fn gather_dns(
    ctx: &Context,
    domain: &str,
    resolve_all: impl FnOnce(Vec<String>) -> Vec<String>,
) -> DnsFacts {
    let names = ctx
        .scans
        .iter()
        .filter(|s| ctx.participates(s))
        .map(|s| format!("{}.{domain}", s.entry.name))
        .collect();
    DnsFacts {
        resolvable: resolve_all(names),
    }
}

/// The subset of `names` that resolves through the host's resolver —
/// `/etc/hosts` first, DNS behind it: exactly the path every client
/// dial takes.
///
/// Bounded as a batch: getaddrinfo has no cancellation, so each lookup
/// runs on its own thread (one per name — the catalog caps the count)
/// and every receiver waits only the *remaining* shared budget, so a
/// black-holed resolver costs one deadline in total, not one per name.
/// A name that answers nothing in time is judged unresolvable — an
/// answer that never comes is a diagnosis, not a hang, the aggregation
/// probes' rule. Stranded lookup threads exit when their getaddrinfo
/// does; doctor is a one-shot process, so at worst they outlive the
/// report by seconds.
fn resolve_all_on_host(names: Vec<String>) -> Vec<String> {
    use std::net::ToSocketAddrs;
    const RESOLVE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);
    let started = std::time::Instant::now();
    // Two explicit phases — every lookup must be in flight before the
    // first receiver starts waiting, or the loop degrades back to one
    // deadline per name.
    let mut lookups = Vec::new();
    for name in names {
        let (tx, rx) = std::sync::mpsc::channel();
        let target = (name.clone(), 0_u16);
        std::thread::spawn(move || {
            let resolved = target
                .to_socket_addrs()
                .is_ok_and(|mut addrs| addrs.next().is_some());
            // The receiver is gone when the budget already ran out; the
            // late answer is the judged-unresolvable outcome anyway.
            let _ = tx.send(resolved);
        });
        lookups.push((name, rx));
    }
    let mut resolvable = Vec::new();
    for (name, rx) in lookups {
        let remaining = RESOLVE_DEADLINE.saturating_sub(started.elapsed());
        if rx.recv_timeout(remaining).unwrap_or(false) {
            resolvable.push(name);
        }
    }
    resolvable
}

// ---- rp platform defaults ----

/// `rp.orchestrator-registration-removed`: the surface rp retired, since
/// orchestrators start their own runs — a `plugins[]` entry with
/// `type: "orchestrator"`, or a `session.session_state_file` key. rp
/// refuses to start over either, naming the same migration; doctor says
/// so before the next night does and, like `config.retired-keys`, offers
/// the deletion as the fix. The plugin ops are filed highest index first,
/// since each removes an array element by position.
fn rp_retired_orchestrator_surface(ctx: &Context) -> Vec<Check> {
    // Verbatim rp's `config::ORCHESTRATOR_REGISTRATION_REMOVED`, so the
    // remediation reads the same from rp's own refusal and from doctor.
    const MIGRATION: &str = "orchestrator registrations were removed; start runs at \
                             session-runner — see docs/services/session-runner.md";
    let mut checks = Vec::new();
    let Some(rp_scan) = ctx.scan("rp") else {
        return checks;
    };
    let Some(rp) = scan::view::<RpView>(rp_scan).and_then(Result::ok) else {
        return checks;
    };
    let orchestrators = rp
        .plugins
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            entry.get("type").and_then(serde_json::Value::as_str) == Some("orchestrator")
        })
        .rev();
    for (idx, entry) in orchestrators {
        let name = entry
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("plugin");
        checks.push(
            Check::fail(
                "rp.orchestrator-registration-removed",
                Some("rp".to_string()),
                format!(
                    "rp.json plugins.{idx} ({name}) is an orchestrator registration — \
                     {MIGRATION}; rp refuses to start while the entry is present"
                ),
                Some(format!(
                    "delete plugins.{idx} ({name}); rp registers no orchestrator and the \
                     service starts its own runs"
                )),
            )
            .with_fixes(vec![crate::report::FixOp::RemoveKey {
                service: "rp".to_string(),
                pointer: format!("/plugins/{idx}"),
            }]),
        );
    }
    if rp
        .session
        .as_ref()
        .is_some_and(|s| s.session_state_file.is_some())
    {
        checks.push(
            Check::fail(
                "rp.orchestrator-registration-removed",
                Some("rp".to_string()),
                format!(
                    "rp.json carries session.session_state_file — the session registry it \
                     named was removed with the orchestrator registrations ({MIGRATION}); \
                     rp keeps no run state and refuses to start while the key is present"
                ),
                Some("delete session.session_state_file; nothing replaces it".to_string()),
            )
            .with_fixes(vec![crate::report::FixOp::RemoveKey {
                service: "rp".to_string(),
                pointer: "/session/session_state_file".to_string(),
            }]),
        );
    }
    checks
}

fn rp_platform_defaults(ctx: &Context) -> Vec<Check> {
    let mut checks = Vec::new();
    let Some(rp_scan) = ctx.scan("rp") else {
        return checks;
    };
    let Some(rp) = scan::view::<RpView>(rp_scan).and_then(Result::ok) else {
        return checks;
    };
    let Some(dir) = rp.session.and_then(|s| s.data_directory) else {
        return checks;
    };
    let path = Path::new(&dir);
    if path.is_dir() {
        // Packaged Linux: existence is not enough — under systemd rp runs
        // as the rusty-photon user, and a root-owned directory from a
        // sudo'd first run is a classic way to strand session
        // persistence. Judged from ownership and mode (gathered facts),
        // so ACLs are invisible. Dev checkouts keep the existence-only
        // check, and so do macOS/Windows installs — brew services run as
        // the operator and the MSI's services as LocalSystem, so there is
        // no rusty-photon user to judge for.
        let unwritable = (ctx.mode == Mode::Packaged && ctx.facts.platform == Platform::Linux)
            .then_some(ctx.hardware.as_ref())
            .flatten()
            .and_then(|hw| {
                let node = hw.paths.get(&dir)?;
                let user = hw.service_user?;
                let identity = rusty_photon_doctor_checks::Identity {
                    uid: user.uid,
                    gids: vec![user.gid],
                };
                (!identity.can_write_dir(node)).then_some((node.mode, node.uid, node.gid))
            });
        match unwritable {
            Some((mode, uid, gid)) => checks.push(Check::fail(
                "rp.data-directory",
                Some("rp".to_string()),
                format!(
                    "session.data_directory {dir} exists but is not writable by \
                     the {} user (mode {mode:o}, uid {uid}, gid {gid}) — judged \
                     from ownership and mode, so ACLs are invisible to this check",
                    crate::hardware::SERVICE_USER
                ),
                Some(format!(
                    "chown it to the service user: `chown {}: {dir}`",
                    crate::hardware::SERVICE_USER
                )),
            )),
            None => checks.push(Check::ok(
                "rp.data-directory",
                Some("rp".to_string()),
                format!("session.data_directory {dir} exists"),
            )),
        }
    } else {
        checks.push(Check::fail(
            "rp.data-directory",
            Some("rp".to_string()),
            format!(
                "session.data_directory {dir} does not exist — session state \
                 cannot persist, and rp's scaffold default is not valid on every \
                 platform"
            ),
            Some(format!(
                "create it (`mkdir -p {dir}`) or point rp elsewhere"
            )),
        ));
    }
    checks
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[allow(clippy::unreachable)]
mod tests {
    use super::*;
    use rusty_photon_doctor_checks::report::Status;

    fn config_only_ctx(config_dir: &Path) -> Context {
        let facts: PlatformFacts =
            serde_json::from_value(serde_json::json!({ "platform": "linux" })).unwrap();
        Context::gather(config_dir.to_path_buf(), facts)
    }

    #[test]
    fn test_tls_absent_fix_points_at_the_wildcard_pair_on_an_acme_install() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("ppba-driver.json"),
            r#"{ "server": { "port": 11112 } }"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("acme.json"), "{}").unwrap();
        let pki = dir.path().join("pki");
        std::fs::create_dir_all(&pki).unwrap();
        std::fs::write(pki.join("acme-cert.pem"), "cert").unwrap();
        std::fs::write(pki.join("acme-key.pem"), "key").unwrap();
        let ctx = config_only_ctx(dir.path());
        let scan = ctx.scan("ppba-driver").unwrap();
        let checks = tls_auth_absent(&ctx, scan);
        let tls = checks.iter().find(|c| c.name == "tls.absent").unwrap();
        match &tls.fixes[..] {
            [crate::report::FixOp::SetObject { pointer, value, .. }] => {
                assert_eq!(pointer, "/server/tls");
                let cert = value["cert"].as_str().unwrap();
                let key = value["key"].as_str().unwrap();
                assert!(cert.ends_with("acme-cert.pem"), "{cert}");
                assert!(key.ends_with("acme-key.pem"), "{key}");
                assert!(
                    !cert.contains("ppba-driver"),
                    "no per-service self-signed pair on an ACME install: {cert}"
                );
            }
            other => unreachable!("expected one SetObject fix, got {other:?}"),
        }
    }

    #[test]
    fn test_tls_absent_plans_no_fix_while_the_acme_pair_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("ppba-driver.json"),
            r#"{ "server": { "port": 11112 } }"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("acme.json"), "{}").unwrap();
        let ctx = config_only_ctx(dir.path());
        let scan = ctx.scan("ppba-driver").unwrap();
        let checks = tls_auth_absent(&ctx, scan);
        let tls = checks.iter().find(|c| c.name == "tls.absent").unwrap();
        assert!(
            tls.fixes.is_empty(),
            "a missing wildcard pair is renewal's to recover: {:?}",
            tls.fixes
        );
        let suggestion = tls.suggestion.as_deref().unwrap();
        assert!(suggestion.contains("doctor tls renew"), "{suggestion}");
    }

    #[test]
    fn test_tls_expiry_fails_on_an_unreadable_certificate() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = config_only_ctx(dir.path());
        let scan = &ctx.scans[0];
        // A directory at the cert path: read_to_string errors while the
        // path itself exists.
        let check = tls_expiry(&ctx, scan, dir.path());
        assert_eq!(check.status, Status::Fail);
        assert!(
            check.detail.contains("could not be read"),
            "{}",
            check.detail
        );
    }

    #[test]
    fn test_expiry_window_days_reads_the_acme_config_for_the_wildcard() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("acme.json"),
            serde_json::json!({
                "email": "ops@example.com",
                "domain": "observatory.test",
                "dns_provider": "cloudflare",
                "dns_credentials": { "api_token": "tok" },
                "renewal_days_before_expiry": 33,
            })
            .to_string(),
        )
        .unwrap();
        let ctx = config_only_ctx(dir.path());
        assert_eq!(expiry_window_days(&ctx, Path::new("pki/acme-cert.pem")), 33);
        // A self-signed pair keeps the 30-day default even with acme.json.
        assert_eq!(expiry_window_days(&ctx, Path::new("pki/rp.pem")), 30);
    }

    #[test]
    fn test_expiry_window_days_defaults_without_acme_json() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = config_only_ctx(dir.path());
        assert_eq!(expiry_window_days(&ctx, Path::new("pki/acme-cert.pem")), 30);
    }

    #[test]
    fn test_start_command_speaks_each_platforms_language() {
        assert_eq!(
            start_command(Platform::Linux, "rusty-photon-rp"),
            "systemctl start rusty-photon-rp"
        );
        assert_eq!(
            start_command(Platform::Windows, "rusty-photon-rp"),
            "Start-Service rusty-photon-rp"
        );
        assert_eq!(
            start_command(Platform::Macos, "rusty-photon-rp-nightly"),
            "brew services start rusty-photon-rp-nightly"
        );
    }

    // ---- tls.absent / auth.absent on a missing config file ----

    #[test]
    fn test_tls_auth_file_absent_warns_a_self_defaulting_service_unfixably() {
        let dir = tempfile::tempdir().unwrap();
        let entry = catalog::entry("zwo-camera").unwrap();
        let scan = scan::scan_service(dir.path(), entry);
        assert!(matches!(scan.server, ServerBlock::FileAbsent));

        let checks = tls_auth_file_absent(&scan);
        assert_eq!(checks.len(), 2);

        let tls = checks
            .iter()
            .find(|c| c.name == "tls.absent")
            .expect("tls.absent");
        assert_eq!(tls.status, Status::Warn);
        assert!(
            tls.fixes.is_empty(),
            "no config file exists to provision into"
        );
        assert!(
            tls.detail.contains("never started"),
            "should name both possible causes: {}",
            tls.detail
        );

        let auth = checks
            .iter()
            .find(|c| c.name == "auth.absent")
            .expect("auth.absent");
        assert_eq!(auth.status, Status::Warn);
        assert_eq!(
            auth.fixes,
            Vec::<rusty_photon_doctor_checks::report::FixOp>::new()
        );
    }

    /// A packaged context whose units carry a gathered failure state.
    fn failure_ctx(dir: &Path, platform: &str, units: &[(&str, bool)]) -> Context {
        let units: Vec<serde_json::Value> = units
            .iter()
            .map(|(name, failed)| serde_json::json!({ "name": name, "failed": failed }))
            .collect();
        let facts: PlatformFacts = serde_json::from_value(serde_json::json!({
            "platform": platform,
            "units": units,
        }))
        .unwrap();
        Context::gather(dir.to_path_buf(), facts)
    }

    #[test]
    fn test_failed_units_names_the_unit_and_the_service_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = failure_ctx(
            dir.path(),
            "linux",
            &[("rusty-photon-rp", true), ("rusty-photon-sentinel", false)],
        );

        let checks = failed_units(&ctx);
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert_eq!(checks[0].status, Status::Fail);
        assert_eq!(checks[0].service.as_deref(), Some("rp"));
        assert!(checks[0].detail.contains("rusty-photon-rp"), "{checks:?}");
        assert!(
            checks[0]
                .suggestion
                .as_ref()
                .unwrap()
                .contains("journalctl"),
            "{:?}",
            checks[0].suggestion
        );
    }

    #[test]
    fn test_a_failed_renewal_job_says_what_it_costs() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = failure_ctx(dir.path(), "linux", &[("rusty-photon-renew", true)]);

        let checks = failed_units(&ctx);
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert_eq!(
            checks[0].service, None,
            "the renewal one-shot is a job, not a catalog service"
        );
        assert!(
            checks[0].detail.contains("renewed"),
            "a failed renewal must name the consequence, not just the state: {}",
            checks[0].detail
        );
    }

    #[test]
    fn test_failed_units_is_ok_when_every_unit_is_healthy_and_silent_when_ungathered() {
        let dir = tempfile::tempdir().unwrap();
        let healthy = failure_ctx(dir.path(), "linux", &[("rusty-photon-rp", false)]);
        let checks = failed_units(&healthy);
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert_eq!(checks[0].status, Status::Ok);

        // Windows gathers no failure state: no row either way.
        let ungathered = packaged_ctx(dir.path(), "windows", "rusty-photon-rp");
        assert!(failed_units(&ungathered).is_empty());
    }

    #[test]
    fn test_a_failed_unit_on_macos_is_pointed_at_brew() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = failure_ctx(dir.path(), "macos", &[("rusty-photon-rp", true)]);
        let suggestion = failed_units(&ctx)[0].suggestion.clone().unwrap();
        assert!(suggestion.contains("brew services"), "{suggestion}");
    }

    fn mismatch(path: &Path, essential: bool) -> crate::provision::OwnershipMismatch {
        crate::provision::OwnershipMismatch {
            path: path.to_path_buf(),
            essential,
        }
    }

    #[test]
    fn test_pki_ownership_is_ok_on_a_tree_this_run_owns() {
        let dir = tempfile::tempdir().unwrap();
        let pki = dir.path().join("pki");
        std::fs::create_dir_all(&pki).unwrap();
        std::fs::write(pki.join("ca.pem"), "cert").unwrap();
        let ctx = config_only_ctx(dir.path());

        let checks = pki_ownership(&ctx);
        if !cfg!(unix) {
            // Windows has no owner to compare material against, so the
            // check says nothing rather than claiming a tree is fine.
            assert!(checks.is_empty(), "{checks:?}");
            return;
        }
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert_eq!(checks[0].name, "tls.ownership");
        assert_eq!(checks[0].status, Status::Ok);
    }

    #[test]
    fn test_pki_ownership_says_nothing_without_material_to_judge() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            pki_ownership(&config_only_ctx(dir.path())).is_empty(),
            "a host that has never been provisioned has no ownership story"
        );
        // Nor about a config root that is not there at all: there is no
        // owner to compare against, which is silence, not a verdict.
        let absent = dir.path().join("never-created");
        assert!(pki_ownership(&config_only_ctx(&absent)).is_empty());
    }

    #[test]
    fn test_pki_ownership_fails_on_material_and_warns_on_strays_separately() {
        let dir = tempfile::tempdir().unwrap();
        let pki = dir.path().join("pki");
        let ctx = config_only_ctx(dir.path());
        let ownership = crate::provision::PkiOwnership {
            uid: 109,
            gid: 114,
            examined: 4,
            mismatched: vec![
                mismatch(&pki.join("zwo-camera-key.pem"), true),
                mismatch(&pki.join("ca.srl"), false),
            ],
        };

        let checks = ownership_checks(&ctx, &ownership);
        assert_eq!(checks.len(), 2, "{checks:?}");
        let failure = checks.iter().find(|c| c.status == Status::Fail).unwrap();
        // Built as a path, not spelled with a separator: the detail renders
        // whatever the platform uses.
        let material = Path::new("pki").join("zwo-camera-key.pem");
        assert!(
            failure.detail.contains(&material.display().to_string()),
            "the failure names the material, relative to the config root: {}",
            failure.detail
        );
        assert!(!failure.detail.contains("ca.srl"), "{}", failure.detail);
        assert!(
            failure
                .suggestion
                .as_ref()
                .unwrap()
                .contains("chown 109:114"),
            "{:?}",
            failure.suggestion
        );

        let stray = checks.iter().find(|c| c.status == Status::Warn).unwrap();
        let srl = Path::new("pki").join("ca.srl");
        assert!(
            stray.detail.contains(&srl.display().to_string()),
            "{}",
            stray.detail
        );
        assert!(
            !stray.detail.contains("zwo-camera-key.pem"),
            "a stray warning must not restate the failure: {}",
            stray.detail
        );
    }

    #[test]
    fn test_pki_ownership_caps_the_names_it_lists() {
        let dir = tempfile::tempdir().unwrap();
        let pki = dir.path().join("pki");
        let ctx = config_only_ctx(dir.path());
        let mismatched: Vec<_> = (0..7)
            .map(|i| mismatch(&pki.join(format!("service-{i}.pem")), true))
            .collect();
        let ownership = crate::provision::PkiOwnership {
            uid: 0,
            gid: 0,
            examined: 7,
            mismatched,
        };

        let checks = ownership_checks(&ctx, &ownership);
        let detail = &checks[0].detail;
        assert!(detail.contains("service-4.pem"), "{detail}");
        assert!(
            detail.contains("and 2 more") && !detail.contains("service-5.pem"),
            "a wholly foreign-owned tree names a few files, not all of them: {detail}"
        );
    }

    #[test]
    fn test_tls_auth_file_absent_stays_silent_for_a_config_gated_service() {
        let dir = tempfile::tempdir().unwrap();
        let entry = catalog::entry("plate-solver").unwrap();
        assert!(entry.config_gated);
        let scan = scan::scan_service(dir.path(), entry);
        assert!(tls_auth_file_absent(&scan).is_empty());
    }

    fn packaged_ctx(dir: &Path, platform: &str, unit: &str) -> Context {
        let facts: PlatformFacts = serde_json::from_value(serde_json::json!({
            "platform": platform,
            "units": [ { "name": unit } ],
        }))
        .unwrap();
        Context::gather(dir.to_path_buf(), facts)
    }

    #[test]
    fn test_tls_and_auth_warns_an_installed_self_defaulting_service_with_no_config() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = packaged_ctx(dir.path(), "linux", "rusty-photon-zwo-camera");
        let checks = tls_and_auth(&ctx);
        assert!(checks
            .iter()
            .any(|c| c.name == "tls.absent" && c.service.as_deref() == Some("zwo-camera")));
        assert!(checks
            .iter()
            .any(|c| c.name == "auth.absent" && c.service.as_deref() == Some("zwo-camera")));
    }

    #[test]
    fn test_tls_and_auth_stays_silent_for_an_installed_config_gated_service_with_no_config() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = packaged_ctx(dir.path(), "linux", "rusty-photon-plate-solver");
        let checks = tls_and_auth(&ctx);
        assert!(!checks
            .iter()
            .any(|c| (c.name == "tls.absent" || c.name == "auth.absent")
                && c.service.as_deref() == Some("plate-solver")));
    }

    /// `condition_path` is a Linux/systemd-only fact — Windows carries no
    /// equivalent, so the remedy must fall back to the portable
    /// `config_gated` catalog flag instead of wrongly claiming the service
    /// self-creates its defaults.
    #[test]
    fn test_inventory_names_a_hand_written_config_for_a_gated_service_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = packaged_ctx(dir.path(), "windows", "rusty-photon-plate-solver");
        let checks = inventory(&ctx);
        let check = checks
            .iter()
            .find(|c| {
                c.name == "inventory.unit-without-config"
                    && c.service.as_deref() == Some("plate-solver")
            })
            .expect("inventory.unit-without-config");
        let suggestion = check.suggestion.as_deref().unwrap_or_default();
        assert!(suggestion.contains("no sensible default"), "{suggestion}");
        assert!(
            !suggestion.contains("self-creates"),
            "a config-gated service never self-creates: {suggestion}"
        );
        // The detail text must not blame "never started" on a service that
        // structurally can't start without an operator-written config first.
        assert!(!check.detail.contains("never started"), "{}", check.detail);
        assert!(
            check.detail.contains("cannot start without one"),
            "{}",
            check.detail
        );
    }

    // ---- Client-target joins ----

    fn write_json(dir: &Path, name: &str, value: serde_json::Value) {
        std::fs::write(dir.join(name), value.to_string()).unwrap();
    }

    /// A minted observatory credential on disk — what `--fix`'s
    /// provisioning pass leaves behind before these checks ever run.
    fn stage_pki(dir: &Path, password: &str) {
        std::fs::create_dir_all(dir.join("pki")).unwrap();
        std::fs::write(dir.join("pki/ca.pem"), "stub-ca-pem").unwrap();
        std::fs::write(dir.join("pki/credential"), format!("{password}\n")).unwrap();
    }

    #[test]
    fn test_is_loopback_host() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("::1"));
        // DNS names are case-insensitive, and a monitor's `host` field
        // arrives exactly as the config spells it.
        assert!(is_loopback_host("LOCALHOST"));
        assert!(is_loopback_host("LocalHost"));
        assert!(!is_loopback_host("10.0.0.5"));
        assert!(!is_loopback_host("rig.local"));
    }

    #[test]
    fn test_parse_target_url_requires_an_explicit_port() {
        assert_eq!(
            parse_target_url("https://host:11115/x"),
            Some(("https".to_string(), "host".to_string(), 11115))
        );
        assert!(parse_target_url("https://host/x").is_none());
        assert!(parse_target_url("not a url").is_none());
    }

    #[test]
    fn test_rewrite_scheme_preserves_the_url_verbatim_without_adding_a_trailing_slash() {
        // A parse-and-reserialize round trip would normalize
        // "http://host:port" into "http://host:port/" — a client that
        // concatenates a "/"-prefixed path onto the base URL without
        // trimming would 404 on the stray trailing slash.
        assert_eq!(
            rewrite_scheme("http://127.0.0.1:11115", "https").unwrap(),
            "https://127.0.0.1:11115"
        );
        assert_eq!(
            rewrite_scheme("https://host:11114/dash?x=1", "http").unwrap(),
            "http://host:11114/dash?x=1"
        );
        assert!(rewrite_scheme("not a url", "https").is_none());
        // `Url::scheme()` lowercases; stripping it off the raw string
        // would silently fail to match an uppercase input scheme.
        assert_eq!(
            rewrite_scheme("HTTP://127.0.0.1:11115", "https").unwrap(),
            "https://127.0.0.1:11115"
        );
    }

    #[test]
    fn test_rewrite_host_preserves_the_url_verbatim_without_adding_a_trailing_slash() {
        // Same hazard as the scheme rewrite: a parse-and-reserialize
        // round trip would append a trailing slash to an origin-only URL.
        assert_eq!(
            rewrite_host("https://127.0.0.1:11115", "rp.pier1.example.com").unwrap(),
            "https://rp.pier1.example.com:11115"
        );
        assert_eq!(
            rewrite_host("http://localhost:11114/dash?x=1", "sentinel.d.io").unwrap(),
            "http://sentinel.d.io:11114/dash?x=1"
        );
        assert!(rewrite_host("not a url", "rp.d.io").is_none());
    }

    #[test]
    fn test_rewrite_host_handles_bracketed_ipv6_and_bails_without_a_port() {
        assert_eq!(
            rewrite_host("https://[::1]:11115/x", "rp.pier1.example.com").unwrap(),
            "https://rp.pier1.example.com:11115/x"
        );
        // A URL with no explicit port never resolves a join, so there is
        // nothing to rewrite it for.
        assert!(rewrite_host("https://127.0.0.1/x", "rp.d.io").is_none());
    }

    /// A parsed `acme.json` in the config root — the flip's declared
    /// target state.
    fn stage_acme(dir: &Path, domain: &str, staging: bool) {
        write_json(
            dir,
            "acme.json",
            serde_json::json!({
                "email": format!("ops@{domain}"),
                "domain": domain,
                "dns_provider": "cloudflare",
                "dns_credentials": { "api_token": "$CF_TOKEN" },
                "staging": staging,
            }),
        );
    }

    #[test]
    fn test_resolve_join_target_joins_the_exact_public_acme_name() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112 } }),
        );
        stage_acme(dir.path(), "pier1.example.com", false);
        let ctx = config_only_ctx(dir.path());
        let target = resolve_join_target(&ctx, "ppba-driver.pier1.example.com", 11112)
            .expect("the port-matched service's own public name joins");
        assert_eq!(target.entry.name, "ppba-driver");
        // DNS names are case-insensitive; a config-spelled variant still
        // names the same host.
        assert!(resolve_join_target(&ctx, "PPBA-Driver.Pier1.Example.COM", 11112).is_some());
        // Another service's name on this port, a nested subdomain, and a
        // foreign domain are all somebody else's address — never joined.
        assert!(resolve_join_target(&ctx, "sentinel.pier1.example.com", 11112).is_none());
        assert!(resolve_join_target(&ctx, "ppba-driver.rig.pier1.example.com", 11112).is_none());
        assert!(resolve_join_target(&ctx, "ppba-driver.other.example.com", 11112).is_none());
    }

    #[test]
    fn test_resolve_join_target_keeps_the_loopback_only_shape_without_a_readable_acme_json() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112 } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(resolve_join_target(&ctx, "ppba-driver.pier1.example.com", 11112).is_none());
        // Present but unreadable keeps the same shape rather than guess.
        std::fs::write(dir.path().join("acme.json"), "{}").unwrap();
        let ctx = config_only_ctx(dir.path());
        assert!(resolve_join_target(&ctx, "ppba-driver.pier1.example.com", 11112).is_none());
        assert!(resolve_join_target(&ctx, "127.0.0.1", 11112).is_some());
    }

    #[test]
    fn test_an_unparsable_client_url_files_no_verdict() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "not a url" } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(client_target_joins(&ctx).is_empty());
    }

    #[test]
    fn test_an_unspliceable_url_reports_the_break_without_a_rewrite() {
        // `Url::host_str()` lowercases, so an uppercase loopback host
        // joins and fires the hostname leg, but the raw string offers no
        // splice point — the break is reported with no fix rather than a
        // guessed rewrite.
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "https://LOCALHOST:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("the hostname break must still be reported");
        assert!(
            transport.detail.contains("update it by hand"),
            "{}",
            transport.detail
        );
        assert!(transport.fixes.is_empty(), "{:?}", transport.fixes);
    }

    #[test]
    fn test_acme_loopback_url_composes_scheme_and_host_into_one_fix() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "http://127.0.0.1:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("scheme and hostname breaks must be reported");
        assert!(
            transport.detail.contains("hostname verification"),
            "{}",
            transport.detail
        );
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString { pointer, value, .. }] => {
                assert_eq!(pointer, "/rp/base_url");
                // One composed value — two ops on the same pointer would
                // silently drop whichever applied first.
                assert_eq!(value, "https://rp.pier1.example.com:11115");
            }
            other => unreachable!("expected one composed URL rewrite, got {other:?}"),
        }
    }

    #[test]
    fn test_acme_staging_reports_the_loopback_break_without_a_fix() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", true);
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "https://127.0.0.1:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("the hostname break is real regardless of staging");
        assert!(transport.detail.contains("staging"), "{}", transport.detail);
        assert!(
            transport.fixes.is_empty(),
            "doctor never converges clients onto a publicly-untrusted certificate: {:?}",
            transport.fixes
        );
    }

    #[test]
    fn test_a_case_variant_monitor_host_still_joins_and_gets_the_host_fix() {
        // A monitor's `host` reaches the join exactly as the config
        // spells it (no URL parser lowercases it) — `LOCALHOST` names
        // the same machine and must not silently skip the join.
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 },
                "monitors": [ { "type": "alpaca_safety_monitor", "name": "PPBA",
                    "host": "LOCALHOST", "port": 11112, "scheme": "https" } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a case-variant loopback host must still be judged");
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString { pointer, value, .. }] => {
                assert_eq!(pointer, "/monitors/0/host");
                assert_eq!(value, "ppba-driver.pier1.example.com");
            }
            other => unreachable!("expected one host fix, got {other:?}"),
        }
    }

    #[test]
    fn test_sentinel_monitor_loopback_host_is_moved_to_the_public_name() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 },
                "monitors": [ { "type": "alpaca_safety_monitor", "name": "PPBA",
                    "host": "127.0.0.1", "port": 11112, "scheme": "https" } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| {
                c.name == "joins.client-transport" && c.service.as_deref() == Some("sentinel")
            })
            .expect("the monitor's loopback host must be reported");
        assert!(
            transport.detail.contains("monitors[0].host"),
            "{}",
            transport.detail
        );
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString { pointer, value, .. }] => {
                assert_eq!(pointer, "/monitors/0/host");
                assert_eq!(value, "ppba-driver.pier1.example.com");
            }
            other => unreachable!("expected one host fix, got {other:?}"),
        }
    }

    #[test]
    fn test_ui_htmx_rp_scheme_mismatch_is_flagged_and_fixed() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "http://127.0.0.1:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a transport mismatch must be reported");
        assert_eq!(transport.status, Status::Fail);
        assert!(
            transport.detail.contains("uses http"),
            "{}",
            transport.detail
        );
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "ui-htmx");
                assert_eq!(pointer, "/rp/base_url");
                assert_eq!(value, "https://127.0.0.1:11115");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_an_unsupported_scheme_against_a_plain_http_target_is_flagged_and_fixed() {
        let dir = tempfile::tempdir().unwrap();
        // "ftp" is neither "http" nor "https" — a naive `!= "https"`
        // comparison would treat it as equivalent to "http" and silently
        // accept it against this plain-HTTP (no tls block) target.
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "ftp://127.0.0.1:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("an unsupported scheme must be reported even against a plain-HTTP target");
        assert_eq!(transport.status, Status::Fail);
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "ui-htmx");
                assert_eq!(pointer, "/rp/base_url");
                assert_eq!(value, "http://127.0.0.1:11115");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_ui_htmx_rp_flags_missing_ca_trust_for_a_self_signed_target() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/rp.pem", "key": "/pki/rp-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "https://127.0.0.1:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("missing CA trust must be reported");
        assert_eq!(transport.status, Status::Fail);
        assert!(
            transport.detail.contains("self-signed"),
            "{}",
            transport.detail
        );
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "ui-htmx");
                assert_eq!(pointer, "/rp/ca_cert_path");
                assert!(
                    std::path::Path::new(value).ends_with("pki/ca.pem"),
                    "{value}"
                );
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_ui_htmx_empty_ca_cert_path_is_treated_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/rp.pem", "key": "/pki/rp-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "https://127.0.0.1:11115", "ca_cert_path": "" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("an empty ca_cert_path must not be mistaken for a working one");
        assert_eq!(transport.status, Status::Fail);
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString { pointer, .. }] => {
                assert_eq!(pointer, "/rp/ca_cert_path");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_ui_htmx_rp_acme_target_needs_no_ca_cert_path() {
        // The post-flip end state: readable acme.json, the target on the
        // wildcard pair, the client on the public name — nothing to say.
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "https://rp.pier1.example.com:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        assert!(
            checks.iter().all(|c| c.name != "joins.client-transport"),
            "a publicly-trusted ACME cert needs no client-side CA: {checks:?}"
        );
    }

    #[test]
    fn test_an_acme_cert_target_without_a_readable_acme_json_still_reports_the_loopback_break() {
        // The wildcard pair is what the target serves regardless of
        // whether acme.json still reads, so a loopback client URL fails
        // hostname verification either way — the break is reported, and
        // only the fix is withheld (no domain to derive the name from).
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "https://127.0.0.1:11115" } }),
        );
        for staged_acme in [None, Some("not json")] {
            if let Some(content) = staged_acme {
                std::fs::write(dir.path().join("acme.json"), content).unwrap();
            }
            let ctx = config_only_ctx(dir.path());
            let checks = client_target_joins(&ctx);
            let transport = checks
                .iter()
                .find(|c| c.name == "joins.client-transport")
                .unwrap_or_else(|| panic!("break must be reported (acme.json {staged_acme:?})"));
            assert!(
                transport.detail.contains("cannot be derived"),
                "{}",
                transport.detail
            );
            assert!(transport.fixes.is_empty(), "{:?}", transport.fixes);
        }
    }

    #[test]
    fn test_ui_htmx_rp_auth_absent_is_flagged_and_fixed() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "http://127.0.0.1:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth")
            .expect("a missing credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "ui-htmx");
                assert_eq!(pointer, "/rp/auth");
                assert_eq!(value["username"], "observatory");
                assert_eq!(value["password"], "s3cret-pw");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_ui_htmx_rp_auth_mismatch_is_suggestion_only() {
        let dir = tempfile::tempdir().unwrap();
        let hash = rp_auth::credentials::hash_password("correct-pw").unwrap();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "http://127.0.0.1:11115",
                        "auth": { "username": "observatory", "password": "wrong-pw" } } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth")
            .expect("a wrong credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        assert!(
            auth.fixes.is_empty(),
            "a present credential is operator intent, never clobbered"
        );
    }

    #[test]
    fn test_ui_htmx_rp_matching_credential_and_scheme_is_silent() {
        // The post-flip end state with auth on: public-name URL against
        // the wildcard pair, verifying credential — nothing to say.
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" },
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "https://rp.pier1.example.com:11115",
                        "auth": { "username": "observatory", "password": "s3cret-pw" } } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(client_target_joins(&ctx).is_empty());
    }

    #[test]
    fn test_ui_htmx_retired_sentinel_block_is_never_joined() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114,
                "tls": { "cert": "/pki/sentinel.pem", "key": "/pki/sentinel-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "http://127.0.0.1:11115" },
                "sentinel": { "base_url": "http://127.0.0.1:11114" } }),
        );
        let ctx = config_only_ctx(dir.path());
        // rp itself does not participate (no config, no unit), and the
        // plain-HTTP sentinel block against a TLS-on sentinel is not a
        // client target: it is retired, which `config.retired-keys` reports.
        assert!(client_target_joins(&ctx).is_empty());
    }

    #[test]
    fn test_non_loopback_host_is_never_joined() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/rp.pem", "key": "/pki/rp-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "http://10.0.0.5:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(client_target_joins(&ctx).is_empty());
    }

    #[test]
    fn test_a_target_with_no_server_block_still_joins_on_its_catalog_default() {
        let dir = tempfile::tempdir().unwrap();
        // rp.json has no "server" key at all — it applies its documented
        // plain-HTTP, no-auth, catalog-default-port (11115) behavior. That
        // is a known state, not guesswork, so the join must still resolve.
        write_json(dir.path(), "rp.json", serde_json::json!({}));
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "https://127.0.0.1:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a plain-HTTP-by-default target against an https client must be reported");
        assert_eq!(transport.status, Status::Fail);
        assert!(
            transport.detail.contains("uses https"),
            "{}",
            transport.detail
        );
    }

    #[test]
    fn test_an_ambiguous_port_collision_is_never_joined() {
        let dir = tempfile::tempdir().unwrap();
        // rp and sentinel both claim port 11115 — ports.collision reports
        // that on its own; the join must not guess which one ui-htmx meant.
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/rp.pem", "key": "/pki/rp-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11115 } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "http://127.0.0.1:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(client_target_joins(&ctx).is_empty());
    }

    #[test]
    fn test_rp_plate_solver_scheme_mismatch_is_flagged_and_fixed() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "plate-solver.json",
            serde_json::json!({ "server": { "port": 11131,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "plate_solver": { "url": "http://localhost:11131" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a scheme mismatch must be reported");
        assert_eq!(transport.status, Status::Fail);
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/plate_solver/url");
                assert_eq!(value, "https://localhost:11131");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_rp_plate_solver_flags_missing_ca_trust_for_a_self_signed_target() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        write_json(
            dir.path(),
            "plate-solver.json",
            serde_json::json!({ "server": { "port": 11131,
                "tls": { "cert": "/pki/plate-solver.pem", "key": "/pki/plate-solver-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "plate_solver": { "url": "https://localhost:11131" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("missing CA trust must be reported");
        assert_eq!(transport.status, Status::Fail);
        assert!(
            transport.detail.contains("self-signed"),
            "{}",
            transport.detail
        );
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/ca_cert");
                assert!(
                    std::path::Path::new(value).ends_with("pki/ca.pem"),
                    "{value}"
                );
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_rp_plate_solver_reports_missing_ca_trust_even_without_local_ca_pem() {
        let dir = tempfile::tempdir().unwrap();
        // No stage_pki: doctor's own pki/ca.pem does not exist on this
        // config dir, so the gap can only be reported, never fixed.
        write_json(
            dir.path(),
            "plate-solver.json",
            serde_json::json!({ "server": { "port": 11131,
                "tls": { "cert": "/pki/plate-solver.pem", "key": "/pki/plate-solver-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "plate_solver": { "url": "https://localhost:11131" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("missing CA trust must be reported even when ca.pem is absent");
        assert_eq!(transport.status, Status::Fail);
        assert!(
            transport.detail.contains("self-signed") && transport.detail.contains("ca_cert"),
            "{}",
            transport.detail
        );
        assert!(
            transport.fixes.is_empty(),
            "no fix is possible without doctor's own CA material: {:?}",
            transport.fixes
        );
    }

    #[test]
    fn test_rp_ca_cert_already_present_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        write_json(
            dir.path(),
            "plate-solver.json",
            serde_json::json!({ "server": { "port": 11131,
                "tls": { "cert": "/pki/plate-solver.pem", "key": "/pki/plate-solver-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 }, "ca_cert": "/pki/ca.pem",
                "plate_solver": { "url": "https://localhost:11131" } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(client_target_joins(&ctx).is_empty());
    }

    #[test]
    fn test_rp_empty_ca_cert_is_treated_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        write_json(
            dir.path(),
            "plate-solver.json",
            serde_json::json!({ "server": { "port": 11131,
                "tls": { "cert": "/pki/plate-solver.pem", "key": "/pki/plate-solver-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 }, "ca_cert": "",
                "plate_solver": { "url": "https://localhost:11131" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("an empty ca_cert must not be mistaken for a working one");
        assert_eq!(transport.status, Status::Fail);
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString { pointer, .. }] => {
                assert_eq!(pointer, "/ca_cert");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_rp_guider_auth_absent_is_flagged_and_fixed() {
        // `equipment.mount.guiding.auth` is the guider target's own
        // credential field, so an absent credential is fully
        // fix-eligible — same contract as ui-htmx's client targets.
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "guider.json",
            serde_json::json!({ "server": { "port": 11129,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "equipment": { "mount": { "alpaca_url": "http://localhost:11117",
                                           "guiding": { "url": "http://localhost:11129" } } } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth")
            .expect("a missing credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        assert!(
            auth.detail.contains("equipment.mount.guiding.url"),
            "{}",
            auth.detail
        );
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/equipment/mount/guiding/auth");
                assert_eq!(value["username"], "observatory");
                assert_eq!(value["password"], "s3cret-pw");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_rp_guider_auth_mismatch_is_suggestion_only() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("correct-pw").unwrap();
        write_json(
            dir.path(),
            "guider.json",
            serde_json::json!({ "server": { "port": 11129,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "equipment": { "mount": { "alpaca_url": "http://localhost:11117",
                                           "guiding": { "url": "http://localhost:11129",
                                                        "auth": { "username": "observatory", "password": "wrong-pw" } } } } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth")
            .expect("a wrong credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        assert!(
            auth.fixes.is_empty(),
            "a present credential is operator intent, never clobbered"
        );
    }

    #[test]
    fn test_guider_device_auth_absent_is_flagged_and_fixed_at_its_own_block() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "zwo-camera.json",
            serde_json::json!({ "server": { "port": 11122,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "guider.json",
            serde_json::json!({ "server": { "port": 11129 },
                "devices": { "camera": { "alpaca_url": "http://localhost:11122" } } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth")
            .expect("a missing credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        assert!(
            auth.detail.contains("devices.camera.alpaca_url"),
            "{}",
            auth.detail
        );
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "guider");
                assert_eq!(pointer, "/devices/camera/auth");
                assert_eq!(value["password"], "s3cret-pw");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_guide_darks_guider_auth_absent_is_flagged_and_fixed_at_its_block() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "guider.json",
            serde_json::json!({ "server": { "port": 11129,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "guide-darks.json",
            serde_json::json!({ "mcp_server_url": "http://localhost:11115/mcp",
                "guider": { "url": "http://localhost:11129" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth" && c.service.as_deref() == Some("guide-darks"))
            .expect("a missing credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        assert!(auth.detail.contains("guider.url"), "{}", auth.detail);
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "guide-darks");
                assert_eq!(pointer, "/guider/auth");
                assert_eq!(value["password"], "s3cret-pw");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_guide_darks_guider_url_follows_the_guider_s_tls() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "guider.json",
            serde_json::json!({ "server": { "port": 11129,
                "tls": { "cert": "/pki/guider.pem", "key": "/pki/guider-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "guide-darks.json",
            serde_json::json!({ "mcp_server_url": "http://localhost:11115/mcp",
                "ca_cert": "/pki/ca.pem",
                "guider": { "url": "http://localhost:11129" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| {
                c.name == "joins.client-transport"
                    && c.service.as_deref() == Some("guide-darks")
                    && c.detail.contains("guider.url")
            })
            .expect("an http URL of a TLS guider must be reported");
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "guide-darks");
                assert_eq!(pointer, "/guider/url");
                assert_eq!(value, "https://localhost:11129");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_pier_cam_camera_auth_absent_is_flagged_and_fixed_at_its_block() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "zwo-camera.json",
            serde_json::json!({ "server": { "port": 11122,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "pier-cam.json",
            serde_json::json!({ "site": { "latitude_degrees": 1.0, "longitude_degrees": 2.0 },
                "camera": { "alpaca_url": "http://localhost:11122" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth" && c.service.as_deref() == Some("pier-cam"))
            .expect("a missing credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        assert!(auth.detail.contains("camera.alpaca_url"), "{}", auth.detail);
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "pier-cam");
                assert_eq!(pointer, "/camera/auth");
                assert_eq!(value["password"], "s3cret-pw");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_pier_cam_camera_url_follows_the_camera_service_s_tls() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "zwo-camera.json",
            serde_json::json!({ "server": { "port": 11122,
                "tls": { "cert": "/pki/zwo-camera.pem", "key": "/pki/zwo-camera-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "pier-cam.json",
            serde_json::json!({ "site": { "latitude_degrees": 1.0, "longitude_degrees": 2.0 },
                "ca_cert": "/pki/ca.pem",
                "camera": { "alpaca_url": "http://localhost:11122" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| {
                c.name == "joins.client-transport"
                    && c.service.as_deref() == Some("pier-cam")
                    && c.detail.contains("camera.alpaca_url")
            })
            .expect("an http URL of a TLS camera service must be reported");
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "pier-cam");
                assert_eq!(pointer, "/camera/alpaca_url");
                assert_eq!(value, "https://localhost:11122");
            }
            other => unreachable!("{other:?}"),
        }
    }

    /// The camera's credential is one `doctor auth rotate` rewrites: its
    /// address names a local service, whose `server.auth` the rotation
    /// re-hashes.
    #[test]
    fn test_pier_cam_camera_auth_is_rotated() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "zwo-camera.json",
            serde_json::json!({ "server": { "port": 11122 } }),
        );
        write_json(
            dir.path(),
            "pier-cam.json",
            serde_json::json!({ "site": { "latitude_degrees": 1.0, "longitude_degrees": 2.0 },
                "camera": { "alpaca_url": "http://localhost:11122" } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(
            rotation_credential_pointers(&ctx)
                .contains(&("pier-cam".to_string(), "/camera/auth".to_string())),
            "{:?}",
            rotation_credential_pointers(&ctx)
        );
    }

    #[test]
    fn test_pier_cam_power_auth_absent_is_flagged_and_fixed_at_its_block() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "upbv2-driver.json",
            serde_json::json!({ "server": { "port": 11127,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "pier-cam.json",
            serde_json::json!({ "site": { "latitude_degrees": 1.0, "longitude_degrees": 2.0 },
                "power": { "output": "Pier Camera", "alpaca_url": "http://localhost:11127" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth" && c.service.as_deref() == Some("pier-cam"))
            .expect("a missing credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        assert!(auth.detail.contains("power.alpaca_url"), "{}", auth.detail);
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "pier-cam");
                assert_eq!(pointer, "/power/auth");
                assert_eq!(value["password"], "s3cret-pw");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_pier_cam_power_url_follows_the_power_box_service_s_tls() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "upbv2-driver.json",
            serde_json::json!({ "server": { "port": 11127,
                "tls": { "cert": "/pki/upbv2-driver.pem", "key": "/pki/upbv2-driver-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "pier-cam.json",
            serde_json::json!({ "site": { "latitude_degrees": 1.0, "longitude_degrees": 2.0 },
                "ca_cert": "/pki/ca.pem",
                "power": { "output": "Pier Camera", "alpaca_url": "http://localhost:11127" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| {
                c.name == "joins.client-transport"
                    && c.service.as_deref() == Some("pier-cam")
                    && c.detail.contains("power.alpaca_url")
            })
            .expect("an http URL of a TLS power box service must be reported");
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "pier-cam");
                assert_eq!(pointer, "/power/alpaca_url");
                assert_eq!(value, "https://localhost:11127");
            }
            other => unreachable!("{other:?}"),
        }
    }

    /// The power box's credential is one `doctor auth rotate` rewrites: its
    /// address names a local service, whose `server.auth` the rotation
    /// re-hashes.
    #[test]
    fn test_pier_cam_power_auth_is_rotated() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "upbv2-driver.json",
            serde_json::json!({ "server": { "port": 11127 } }),
        );
        write_json(
            dir.path(),
            "pier-cam.json",
            serde_json::json!({ "site": { "latitude_degrees": 1.0, "longitude_degrees": 2.0 },
                "power": { "output": "Pier Camera", "alpaca_url": "http://localhost:11127" } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(
            rotation_credential_pointers(&ctx)
                .contains(&("pier-cam".to_string(), "/power/auth".to_string())),
            "{:?}",
            rotation_credential_pointers(&ctx)
        );
    }

    /// pier-cam's config beside rp's and the guider's, as the shared join
    /// reads them.
    fn shared_checks(rp: &serde_json::Value, guider: &serde_json::Value) -> Vec<Check> {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "pier-cam.json",
            serde_json::json!({
                "camera": { "alpaca_url": "https://localhost:11122" },
                "power": { "alpaca_url": "https://localhost:11127", "output": "Pier Camera" } }),
        );
        for (service, port) in [("zwo-camera", 11122), ("upbv2-driver", 11127)] {
            write_json(
                dir.path(),
                &format!("{service}.json"),
                serde_json::json!({ "server": { "port": port } }),
            );
        }
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "equipment": rp }),
        );
        write_json(dir.path(), "guider.json", guider.clone());
        pier_cam_shared_join(&config_only_ctx(dir.path()))
    }

    fn rp_box(outputs: &serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "switches": [
            { "id": "upbv2", "alpaca_url": "https://127.0.0.1:11127", "outputs": outputs } ] })
    }

    #[test]
    fn test_pier_cam_shared_names_an_output_rp_s_power_map_lists_too() {
        let rp = rp_box(&serde_json::json!([{ "name": "Pier Camera", "daily": true }]));
        let checks = shared_checks(&rp, &serde_json::json!({}));
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert_eq!(checks[0].name, "joins.pier-cam-shared");
        assert_eq!(checks[0].status, Status::Warn);
        assert!(checks[0].detail.contains("power_down"), "{checks:?}");
        assert_eq!(checks[0].fixes, Vec::new());
    }

    #[test]
    fn test_pier_cam_shared_names_an_output_rp_protects_with_its_reason() {
        let rp = rp_box(&serde_json::json!([
            { "name": "Pier Camera", "protected": "the host runs off it" }]));
        let checks = shared_checks(&rp, &serde_json::json!({}));
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert!(
            checks[0].detail.contains("the host runs off it"),
            "{checks:?}"
        );
    }

    #[test]
    fn test_pier_cam_shared_names_every_camera_on_the_service_it_restarts() {
        let rp = serde_json::json!({ "cameras": [
            { "id": "asi", "alpaca_url": "https://127.0.0.1:11122", "device_number": 1 },
            { "id": "main", "alpaca_url": "https://127.0.0.1:11121" } ] });
        let guider = serde_json::json!({ "devices": {
            "camera": { "alpaca_url": "https://localhost:11122" } } });
        let checks = shared_checks(&rp, &guider);
        assert_eq!(checks.len(), 1, "{checks:?}");
        let detail = &checks[0].detail;
        assert!(detail.contains("rp's camera \"asi\""), "{detail}");
        assert!(detail.contains("devices.camera"), "{detail}");
        assert!(!detail.contains("main"), "{detail}");
    }

    #[test]
    fn test_pier_cam_shared_is_silent_when_pier_cam_holds_both_alone() {
        let rp = rp_box(&serde_json::json!([{ "name": "Mount" }]));
        let checks = shared_checks(&rp, &serde_json::json!({}));
        assert!(checks.is_empty(), "{checks:?}");
    }

    #[test]
    fn test_pier_cam_shared_is_silent_without_a_power_block() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "pier-cam.json",
            serde_json::json!({ "camera": { "alpaca_url": "http://localhost:11122" } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "equipment": { "cameras": [
                { "id": "asi", "alpaca_url": "http://localhost:11122" } ] } }),
        );
        let checks = pier_cam_shared_join(&config_only_ctx(dir.path()));
        assert!(checks.is_empty(), "{checks:?}");
    }

    fn pier_cam_retired(config: serde_json::Value) -> Vec<Check> {
        let dir = tempfile::tempdir().unwrap();
        write_json(dir.path(), "pier-cam.json", config);
        pier_cam_retired_keys(&config_only_ctx(dir.path()))
    }

    #[test]
    fn test_pier_cam_s_keys_of_a_client_of_rp_are_flagged_for_removal() {
        let checks = pier_cam_retired(serde_json::json!({
            "site": { "latitude_degrees": 1.0, "longitude_degrees": 2.0 },
            "mcp_server_url": "http://localhost:11115/mcp",
            "service_auth": { "username": "u", "password": "p" } }));
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert_eq!(checks[0].name, "config.retired-keys");
        assert_eq!(checks[0].status, Status::Fail);
        let pointers: Vec<&str> = checks[0]
            .fixes
            .iter()
            .map(|fix| match fix {
                crate::report::FixOp::RemoveKey { pointer, .. } => pointer.as_str(),
                other => unreachable!("{other:?}"),
            })
            .collect();
        assert_eq!(pointers, ["/mcp_server_url", "/service_auth"]);
    }

    /// A pier-cam from before the keys retired has no `site` and needs them.
    #[test]
    fn test_pier_cam_s_keys_without_a_site_are_left_alone() {
        let checks = pier_cam_retired(serde_json::json!({
            "mcp_server_url": "http://localhost:11115/mcp" }));
        assert!(checks.is_empty(), "{checks:?}");
    }

    #[test]
    fn test_ui_htmx_survey_camera_auth_absent_is_flagged_and_fixed_at_its_block() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "sky-survey-camera.json",
            serde_json::json!({ "server": { "port": 11116,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "survey_camera": { "url": "http://127.0.0.1:11116" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth" && c.service.as_deref() == Some("ui-htmx"))
            .expect("a missing credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        assert!(auth.detail.contains("survey_camera"), "{}", auth.detail);
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "ui-htmx");
                assert_eq!(pointer, "/survey_camera/auth");
                assert_eq!(value["username"], "observatory");
                assert_eq!(value["password"], "s3cret-pw");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_ui_htmx_survey_camera_url_follows_the_instance_s_tls() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "sky-survey-camera.json",
            serde_json::json!({ "server": { "port": 11116,
                "tls": { "cert": "/pki/sky-survey-camera.pem",
                         "key": "/pki/sky-survey-camera-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "survey_camera": { "url": "http://127.0.0.1:11116",
                                   "ca_cert_path": "/pki/ca.pem" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| {
                c.name == "joins.client-transport"
                    && c.service.as_deref() == Some("ui-htmx")
                    && c.detail.contains("survey_camera.url")
            })
            .expect("an http URL of a TLS survey camera must be reported");
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "ui-htmx");
                assert_eq!(pointer, "/survey_camera/url");
                assert_eq!(value, "https://127.0.0.1:11116");
            }
            other => unreachable!("{other:?}"),
        }
    }

    /// The survey camera's credential is one `doctor auth rotate`
    /// rewrites: its address names a local service, whose `server.auth`
    /// the rotation re-hashes.
    #[test]
    fn test_ui_htmx_survey_camera_auth_is_rotated() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "sky-survey-camera.json",
            serde_json::json!({ "server": { "port": 11116 } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "survey_camera": { "url": "http://127.0.0.1:11116" } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(
            rotation_credential_pointers(&ctx)
                .contains(&("ui-htmx".to_string(), "/survey_camera/auth".to_string())),
            "{:?}",
            rotation_credential_pointers(&ctx)
        );
    }

    /// ap-mount joins as every catalog driver does, by its port: rp's
    /// mount entry and the guider's mount URL each get the scheme fix once
    /// it serves TLS. The cert is named as the ACME wildcard pair so only
    /// the scheme is in play.
    #[test]
    fn test_rp_and_guider_mount_urls_join_ap_mount() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "ap-mount.json",
            serde_json::json!({ "server": { "port": 11133,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "equipment": { "mount": { "alpaca_url": "http://localhost:11133" } } }),
        );
        write_json(
            dir.path(),
            "guider.json",
            serde_json::json!({ "server": { "port": 11129 },
                "devices": { "mount": { "alpaca_url": "http://localhost:11133",
                                        "device_number": 0 } } }),
        );
        let ctx = config_only_ctx(dir.path());
        let mut fixed: Vec<(String, String, String)> = client_target_joins(&ctx)
            .iter()
            .filter(|c| c.name == "joins.client-transport")
            .flat_map(|c| c.fixes.clone())
            .filter_map(|fix| match fix {
                crate::report::FixOp::SetString {
                    service,
                    pointer,
                    value,
                } => Some((service, pointer, value)),
                _ => None,
            })
            .collect();
        fixed.sort();
        assert_eq!(
            fixed,
            [
                (
                    "guider".to_owned(),
                    "/devices/mount/alpaca_url".to_owned(),
                    "https://localhost:11133".to_owned()
                ),
                (
                    "rp".to_owned(),
                    "/equipment/mount/alpaca_url".to_owned(),
                    "https://localhost:11133".to_owned()
                ),
            ]
        );
    }

    #[test]
    fn test_a_guider_device_with_no_address_joins_nothing() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "star-adventurer-gti.json",
            serde_json::json!({ "server": { "port": 11117,
                "tls": { "cert": "/pki/cert.pem", "key": "/pki/key.pem" } } }),
        );
        write_json(
            dir.path(),
            "guider.json",
            serde_json::json!({ "server": { "port": 11129 },
                "devices": { "mount": { "device_number": 0 } } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(
            client_target_joins(&ctx)
                .iter()
                .all(|c| c.service.as_deref() != Some("guider")),
            "a device the guider does not name is no client target"
        );
    }

    #[test]
    fn test_rp_guider_matching_credential_and_scheme_is_silent() {
        let dir = tempfile::tempdir().unwrap();
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "guider.json",
            serde_json::json!({ "server": { "port": 11129,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 }, "ca_cert": "/pki/ca.pem",
                "equipment": { "mount": { "alpaca_url": "http://localhost:11117",
                                           "guiding": { "url": "http://localhost:11129",
                                                        "auth": { "username": "observatory", "password": "s3cret-pw" } } } } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(client_target_joins(&ctx).is_empty());
    }

    #[test]
    fn test_rp_plate_solver_auth_absent_is_flagged_and_fixed() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "plate-solver.json",
            serde_json::json!({ "server": { "port": 11131,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "plate_solver": { "url": "http://localhost:11131" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth")
            .expect("a missing credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/plate_solver/auth");
                assert_eq!(value["username"], "observatory");
                assert_eq!(value["password"], "s3cret-pw");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_rp_plate_solver_auth_mismatch_is_suggestion_only() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("correct-pw").unwrap();
        write_json(
            dir.path(),
            "plate-solver.json",
            serde_json::json!({ "server": { "port": 11131,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "plate_solver": { "url": "http://localhost:11131",
                                   "auth": { "username": "observatory", "password": "wrong-pw" } } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth")
            .expect("a wrong credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        assert!(
            auth.fixes.is_empty(),
            "a present credential is operator intent, never clobbered"
        );
    }

    #[test]
    fn test_rp_plate_solver_matching_credential_and_scheme_is_silent() {
        let dir = tempfile::tempdir().unwrap();
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "plate-solver.json",
            serde_json::json!({ "server": { "port": 11131,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 }, "ca_cert": "/pki/ca.pem",
                "plate_solver": { "url": "http://localhost:11131",
                                   "auth": { "username": "observatory", "password": "s3cret-pw" } } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(client_target_joins(&ctx).is_empty());
    }

    #[test]
    fn test_rp_equipment_mount_scheme_and_auth_are_flagged_and_fixed() {
        // The mount's own alpaca_url (equipment.mount.alpaca_url, a
        // singular object — distinct from equipment.mount.guiding.url)
        // gets the same scheme/auth join treatment as plate_solver/guiding.
        // The target's cert is named as the ACME wildcard pair so only the
        // scheme mismatch is in play here (no CA-trust gap), mirroring
        // test_rp_plate_solver_scheme_mismatch_is_flagged_and_fixed.
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "star-adventurer-gti.json",
            serde_json::json!({ "server": { "port": 11117,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" },
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "equipment": { "mount": { "alpaca_url": "http://localhost:11117" } } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);

        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a scheme mismatch on the mount's own connection must be reported");
        assert_eq!(transport.status, Status::Fail);
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/equipment/mount/alpaca_url");
                assert_eq!(value, "https://localhost:11117");
            }
            other => unreachable!("{other:?}"),
        }

        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth")
            .expect("a missing credential on the mount's own connection must be reported");
        assert_eq!(auth.status, Status::Warn);
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service, pointer, ..
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/equipment/mount/auth");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_rp_equipment_camera_array_entries_are_flagged_and_fixed() {
        // Every equipment.<kind>[].alpaca_url entry (cameras here) is
        // joined the same way, indexed by its position. The
        // target's cert is named as the ACME wildcard pair so only the
        // scheme mismatch is in play here (no CA-trust gap).
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "zwo-camera.json",
            serde_json::json!({ "server": { "port": 11122,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" },
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "equipment": { "cameras": [
                    { "id": "main", "alpaca_url": "http://localhost:11122" }
                ] } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);

        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a scheme mismatch on a camera entry must be reported");
        assert_eq!(transport.status, Status::Fail);
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/equipment/cameras/0/alpaca_url");
                assert_eq!(value, "https://localhost:11122");
            }
            other => unreachable!("{other:?}"),
        }

        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth")
            .expect("a missing credential on a camera entry must be reported");
        assert_eq!(auth.status, Status::Warn);
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service, pointer, ..
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/equipment/cameras/0/auth");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_rp_equipment_target_matching_credential_and_scheme_is_silent() {
        let dir = tempfile::tempdir().unwrap();
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "zwo-camera.json",
            serde_json::json!({ "server": { "port": 11122,
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 }, "ca_cert": "/pki/ca.pem",
                "equipment": { "cameras": [
                    { "id": "main", "alpaca_url": "http://localhost:11122",
                      "auth": { "username": "observatory", "password": "s3cret-pw" } }
                ] } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(client_target_joins(&ctx).is_empty());
    }

    #[test]
    fn test_rp_equipment_kind_with_a_slash_gets_an_escaped_fix_pointer() {
        // `equipment` is opaque, so a kind key may hold a '/': the fix
        // pointer escapes it as `~1` (RFC 6901), where an unescaped one
        // would mis-segment into `/equipment/weird/kind/0/alpaca_url`.
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "zwo-camera.json",
            serde_json::json!({ "server": { "port": 11122,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "equipment": { "weird/kind": [ { "alpaca_url": "http://localhost:11122" } ] } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a scheme mismatch on the odd-keyed entry must be reported");
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString { pointer, .. }] => {
                assert_eq!(pointer, "/equipment/weird~1kind/0/alpaca_url");
            }
            other => unreachable!("{other:?}"),
        }
    }

    // ---- rp's plugin registrations ----
    //
    // The callback-URL join: without it, TLS- or auth-enabling an event
    // plugin leaves rp's webhook client dialling it over `http://`
    // without a credential, every delivery fails, and no check says so.
    // These pin that the registration joins its target the way every
    // other rp client target does — and that the retired orchestrator
    // registration is not joined but reported for removal.

    // Only the registrations rp dials are walked: a registration of a
    // type rp does not dial keeps whatever URL-shaped key its author
    // gave it, and joining it would file a transport verdict on a URL
    // rp never calls and offer to write a credential rp never reads.
    #[test]
    fn test_an_undialed_plugin_with_an_invoke_url_is_not_joined() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "calibrator-flats.json",
            serde_json::json!({ "server": { "port": 11170,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" },
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "plugins": [ { "name": "some-sidecar", "type": "sidecar",
                               "invoke_url": "http://localhost:11170/invoke" } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(client_target_joins(&ctx).is_empty());
    }

    // A tool provider's `mcp_server_url` is a registration rp dials (rp
    // discovers and proxies its tools through the standard client), so
    // it joins like every other client target — the scheme and the
    // credential are both fix-eligible.
    #[test]
    fn test_rp_tool_provider_mcp_server_url_is_joined() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "calibrator-flats.json",
            serde_json::json!({ "server": { "port": 11170,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" },
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "plugins": [ { "name": "ml-quality-classifier", "type": "tool_provider",
                               "mcp_server_url": "http://localhost:11170/mcp" } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);

        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a scheme mismatch against a TLS-on provider must be reported");
        assert_eq!(transport.status, Status::Fail);
        assert!(
            transport.detail.contains("plugins.0.mcp_server_url"),
            "{}",
            transport.detail
        );
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/plugins/0/mcp_server_url");
                assert_eq!(value, "https://localhost:11170/mcp");
            }
            other => unreachable!("{other:?}"),
        }

        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth")
            .expect("a missing provider credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service, pointer, ..
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/plugins/0/auth");
            }
            other => unreachable!("{other:?}"),
        }
    }

    // rp dials no orchestrator registration (it refuses one at load), so
    // its `invoke_url` is not joined — doctor would otherwise offer to
    // wire a credential into an entry rp refuses to read; the
    // retired-surface check reports it instead.
    #[test]
    fn test_a_retired_orchestrator_registration_is_not_joined_but_flagged_for_removal() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "calibrator-flats.json",
            serde_json::json!({ "server": { "port": 11170,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" },
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "plugins": [
                    { "name": "image-analyzer", "type": "event",
                      "webhook_url": "http://localhost:11140/webhook",
                      "subscribes_to": ["exposure_complete"] },
                    { "name": "calibrator-flats", "type": "orchestrator",
                      "invoke_url": "http://localhost:11170/invoke" },
                    { "name": "session-runner", "type": "orchestrator",
                      "invoke_url": "http://localhost:11171/invoke" } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(
            client_target_joins(&ctx).is_empty(),
            "a retired registration must not be joined"
        );

        let checks = rp_retired_orchestrator_surface(&ctx);
        let removals: Vec<_> = checks
            .iter()
            .filter(|c| c.name == "rp.orchestrator-registration-removed")
            .collect();
        assert_eq!(removals.len(), 2, "{checks:?}");
        // Highest index first, so applying the array removals in report
        // order never shifts a later target.
        for (check, idx, name) in [
            (removals[0], 2, "session-runner"),
            (removals[1], 1, "calibrator-flats"),
        ] {
            assert_eq!(check.status, Status::Fail);
            assert_eq!(check.service.as_deref(), Some("rp"));
            assert!(
                check.detail.contains(&format!("plugins.{idx} ({name})"))
                    && check.detail.contains("docs/services/session-runner.md"),
                "{}",
                check.detail
            );
            match &check.fixes[..] {
                [crate::report::FixOp::RemoveKey { service, pointer }] => {
                    assert_eq!(service, "rp");
                    assert_eq!(pointer, &format!("/plugins/{idx}"));
                }
                other => unreachable!("{other:?}"),
            }
        }
    }

    // The other half of the retired surface, `session.session_state_file`:
    // its removal is a plain object-key op.
    #[test]
    fn test_a_retired_session_state_file_key_is_flagged_for_removal() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "session": { "data_directory": "/data/lights",
                             "session_state_file": "/data/session_state.json" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = rp_retired_orchestrator_surface(&ctx);
        assert_eq!(checks.len(), 1, "{checks:?}");
        let check = &checks[0];
        assert_eq!(check.name, "rp.orchestrator-registration-removed");
        assert_eq!(check.status, Status::Fail);
        assert!(
            check.detail.contains("session.session_state_file")
                && check.detail.contains("docs/services/session-runner.md"),
            "{}",
            check.detail
        );
        match &check.fixes[..] {
            [crate::report::FixOp::RemoveKey { service, pointer }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/session/session_state_file");
            }
            other => unreachable!("{other:?}"),
        }
    }

    // A rotation writes only where a config parses; an absent file and one
    // that is not valid JSON are left to the refusal and the provisioning
    // pass.
    #[test]
    fn test_configured_services_are_those_whose_config_parses() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "zwo-camera.json",
            serde_json::json!({ "server": { "port": 11122 } }),
        );
        std::fs::write(dir.path().join("dsd-fp2.json"), "{ not json").unwrap();
        let ctx = config_only_ctx(dir.path());
        assert_eq!(ctx.configured_services(), vec!["zwo-camera".to_string()]);
    }

    // Each way a present config cannot be used names its file. A directory
    // at the config's path cannot be read, even by a privileged run.
    #[test]
    fn test_unusable_configs_name_each_file_and_why() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("dsd-fp2.json")).unwrap();
        std::fs::write(dir.path().join("ppba-driver.json"), "{ not json").unwrap();
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120, "discovery_port": 32227 } }),
        );
        write_json(
            dir.path(),
            "zwo-camera.json",
            serde_json::json!({ "server": { "port": 11122 } }),
        );
        let ctx = config_only_ctx(dir.path());
        let named: BTreeMap<String, String> = ctx
            .unusable_configs()
            .into_iter()
            .map(|(path, why)| {
                (
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    why,
                )
            })
            .collect();
        assert_eq!(named.len(), 3, "{named:?}");
        assert!(
            named["dsd-fp2.json"].starts_with("cannot be read"),
            "{named:?}"
        );
        assert!(
            named["ppba-driver.json"].starts_with("is not valid JSON"),
            "{named:?}"
        );
        assert!(
            named["ui-htmx.json"].starts_with("has a server block its service refuses"),
            "{named:?}"
        );
    }

    // star-adventurer-gti's self-created config on an upgraded install
    // carries the retired flip_range_hours, which the service refuses to
    // load.
    #[test]
    fn test_gti_flip_range_hours_is_flagged_for_removal() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "star-adventurer-gti.json",
            serde_json::json!({ "mount": { "flip_policy": {
                "enabled": false, "flip_range_hours": 0.5,
                "auto_flip_during_tracking": false,
                "auto_flip_at_meridian_offset_hours": 0.0 } } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = gti_retired_keys(&ctx);
        assert_eq!(checks.len(), 1, "{checks:?}");
        let check = &checks[0];
        assert_eq!(check.name, "config.retired-keys");
        assert_eq!(check.status, Status::Fail);
        assert_eq!(check.service.as_deref(), Some("star-adventurer-gti"));
        assert!(
            check.detail.contains("flip_range_hours"),
            "{}",
            check.detail
        );
        match &check.fixes[..] {
            [crate::report::FixOp::RemoveKey { service, pointer }] => {
                assert_eq!(service, "star-adventurer-gti");
                assert_eq!(pointer, "/mount/flip_policy/flip_range_hours");
            }
            other => unreachable!("{other:?}"),
        }
    }

    // zwo-camera's self-created config writes max_adu_reporting; a value
    // under a former name refuses to load, and the check names it.
    fn zwo_camera_check_for(former: &str) -> Check {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "zwo-camera.json",
            serde_json::json!({ "max_adu_reporting": former, "devices": {} }),
        );
        let ctx = config_only_ctx(dir.path());
        let mut checks = zwo_camera_renamed_values(&ctx);
        assert_eq!(checks.len(), 1, "{former}: {checks:?}");
        let check = checks.remove(0);
        assert_eq!(check.name, "config.retired-keys");
        assert_eq!(check.status, Status::Fail);
        assert_eq!(check.service.as_deref(), Some("zwo-camera"));
        assert!(check.detail.contains(former), "{}", check.detail);
        check
    }

    // The default's former name is deleted, not renamed: a zwo-camera from
    // before the rename refuses the new name, and both read an absent field
    // as the default.
    #[test]
    fn test_zwo_camera_former_default_max_adu_name_is_deleted() {
        let check = zwo_camera_check_for("saturation_threshold");
        match &check.fixes[..] {
            [crate::report::FixOp::RemoveKey { service, pointer }] => {
                assert_eq!(service, "zwo-camera");
                assert_eq!(pointer, "/max_adu_reporting");
            }
            other => unreachable!("{other:?}"),
        }
    }

    // A chosen container_full_scale keeps its contract under the new name.
    #[test]
    fn test_zwo_camera_former_zwo_driver_name_is_renamed() {
        let check = zwo_camera_check_for("container_full_scale");
        match &check.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "zwo-camera");
                assert_eq!(pointer, "/max_adu_reporting");
                assert_eq!(value, "zwo_driver");
            }
            other => unreachable!("{other:?}"),
        }
    }

    // A current name, an unknown value (the service's own error names it)
    // and an absent field leave the check silent.
    #[test]
    fn test_zwo_camera_current_or_absent_max_adu_names_are_silent() {
        for config in [
            serde_json::json!({ "max_adu_reporting": "sensor_ceiling" }),
            serde_json::json!({ "max_adu_reporting": "zwo_driver" }),
            serde_json::json!({ "max_adu_reporting": "65535" }),
            serde_json::json!({ "devices": {} }),
        ] {
            let dir = tempfile::tempdir().unwrap();
            write_json(dir.path(), "zwo-camera.json", config.clone());
            let ctx = config_only_ctx(dir.path());
            assert!(zwo_camera_renamed_values(&ctx).is_empty(), "{config}");
        }
    }

    #[test]
    fn test_ui_htmx_sentinel_block_is_flagged_for_removal() {
        let ui: UiHtmxView = serde_json::from_value(serde_json::json!({
            "rp": { "base_url": "http://127.0.0.1:11115" },
            "sentinel": { "base_url": "http://127.0.0.1:11114" }
        }))
        .unwrap();
        let checks = retired_keys(None, Some(&ui));
        assert_eq!(checks.len(), 1, "{checks:?}");
        let check = &checks[0];
        assert_eq!(check.name, "config.retired-keys");
        // ui-htmx starts over the block, so it warns rather than fails.
        assert_eq!(check.status, Status::Warn);
        assert_eq!(check.service.as_deref(), Some("ui-htmx"));
        assert!(check.detail.contains("sentinel"), "{}", check.detail);
        match &check.fixes[..] {
            [crate::report::FixOp::RemoveKey { service, pointer }] => {
                assert_eq!(service, "ui-htmx");
                assert_eq!(pointer, "/sentinel");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_gti_config_without_flip_range_hours_is_silent() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "star-adventurer-gti.json",
            serde_json::json!({ "mount": { "flip_policy": { "enabled": false } } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(gti_retired_keys(&ctx).is_empty());
    }

    // A config with neither retired key is silent.
    #[test]
    fn test_a_config_without_the_retired_surface_is_silent() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "session": { "data_directory": "/data/lights" },
                "plugins": [ { "name": "image-analyzer", "type": "event",
                               "webhook_url": "http://localhost:11140/webhook",
                               "subscribes_to": ["exposure_complete"] } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(rp_retired_orchestrator_surface(&ctx).is_empty());
    }

    // An event plugin's `webhook_url` is the registration rp dials, so
    // it joins like every other client target — both the scheme and the
    // credential are fix-eligible.
    #[test]
    fn test_rp_event_plugin_webhook_url_is_joined() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "calibrator-flats.json",
            serde_json::json!({ "server": { "port": 11170,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" },
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "plugins": [ { "name": "image-analyzer", "type": "event",
                               "webhook_url": "http://localhost:11170/webhook",
                               "subscribes_to": ["exposure_complete"] } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);

        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a scheme mismatch against a TLS-on plugin must be reported");
        assert_eq!(transport.status, Status::Fail);
        assert!(
            transport.detail.contains("plugins.0.webhook_url"),
            "{}",
            transport.detail
        );
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/plugins/0/webhook_url");
                assert_eq!(value, "https://localhost:11170/webhook");
            }
            other => unreachable!("{other:?}"),
        }

        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth")
            .expect("a missing plugin credential must be reported");
        assert_eq!(auth.status, Status::Warn);
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/plugins/0/auth");
                assert_eq!(value["username"], "observatory");
                assert_eq!(value["password"], "s3cret-pw");
            }
            other => unreachable!("{other:?}"),
        }
    }

    // doctor joins by registration type alone and does not re-implement
    // rp's deliverability rule: rp refuses to start on an event
    // registration carrying no `subscribes_to`, so an entry doctor meets
    // on a running rig is one rp dials. A second copy of that rule here
    // could only drift from it.
    #[test]
    fn test_rp_event_plugin_is_joined_without_re_checking_deliverability() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "calibrator-flats.json",
            serde_json::json!({ "server": { "port": 11170,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" },
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "plugins": [ { "name": "image-analyzer", "type": "event",
                               "webhook_url": "http://localhost:11170/webhook" } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);

        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("an event registration is joined on its type alone");
        assert!(
            transport.detail.contains("plugins.0.webhook_url"),
            "{}",
            transport.detail
        );
    }

    #[test]
    fn test_sentinel_monitor_scheme_and_auth_are_flagged_and_fixed() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        let hash = rp_auth::credentials::hash_password("s3cret-pw").unwrap();
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" },
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 },
                "monitors": [ { "type": "alpaca_safety_monitor", "name": "PPBA",
                                 "host": "localhost", "port": 11112, "scheme": "http" } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a monitor scheme mismatch must be reported");
        assert_eq!(transport.status, Status::Fail);
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "sentinel");
                assert_eq!(pointer, "/monitors/0/scheme");
                assert_eq!(value, "https");
            }
            other => unreachable!("{other:?}"),
        }
        let auth = checks
            .iter()
            .find(|c| c.name == "joins.client-auth")
            .expect("a missing per-monitor credential must be reported");
        match &auth.fixes[..] {
            [crate::report::FixOp::SetObject {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "sentinel");
                assert_eq!(pointer, "/monitors/0/auth");
                assert_eq!(value["username"], "observatory");
                assert_eq!(value["password"], "s3cret-pw");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_sentinel_watchdog_rp_url_scheme_is_flagged_without_a_duplicate_auth_check() {
        let dir = tempfile::tempdir().unwrap();
        let hash = rp_auth::credentials::hash_password("x").unwrap();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" },
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 },
                "operation_watchdog": { "rp_url": "http://localhost:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("the watchdog's scheme mismatch must be reported");
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "sentinel");
                assert_eq!(pointer, "/operation_watchdog/rp_url");
                assert_eq!(value, "https://localhost:11115");
            }
            other => unreachable!("{other:?}"),
        }
        // rp's auth requirement is `auth.mismatch`'s job (sentinel's
        // shared `service_auth`), not this join's.
        assert!(
            checks.iter().all(|c| c.name != "joins.client-auth"),
            "{checks:?}"
        );
    }

    #[test]
    fn test_sentinel_monitor_flags_missing_ca_trust_for_a_self_signed_target() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112,
                "tls": { "cert": "/pki/ppba-driver.pem", "key": "/pki/ppba-driver-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 },
                "monitors": [ { "type": "alpaca_safety_monitor", "name": "PPBA",
                                 "host": "localhost", "port": 11112, "scheme": "https" } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a read-only run must report the monitor's missing CA trust");
        assert_eq!(transport.status, Status::Fail);
        assert!(
            transport.detail.contains("self-signed"),
            "{}",
            transport.detail
        );
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "sentinel");
                assert_eq!(pointer, "/ca_cert");
                assert!(
                    std::path::Path::new(value).ends_with("pki/ca.pem"),
                    "{value}"
                );
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_sentinel_watchdog_flags_missing_ca_trust_for_a_self_signed_rp() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/rp.pem", "key": "/pki/rp-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 },
                "operation_watchdog": { "rp_url": "https://localhost:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a read-only run must report the watchdog's missing CA trust");
        assert_eq!(transport.status, Status::Fail);
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service, pointer, ..
            }] => {
                assert_eq!(service, "sentinel");
                assert_eq!(pointer, "/ca_cert");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_sentinel_ca_cert_already_present_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112,
                "tls": { "cert": "/pki/ppba-driver.pem", "key": "/pki/ppba-driver-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 }, "ca_cert": "/pki/ca.pem",
                "monitors": [ { "type": "alpaca_safety_monitor", "name": "PPBA",
                                 "host": "localhost", "port": 11112, "scheme": "https" } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(client_target_joins(&ctx).is_empty());
    }

    #[test]
    fn test_sentinel_empty_ca_cert_is_treated_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112,
                "tls": { "cert": "/pki/ppba-driver.pem", "key": "/pki/ppba-driver-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 }, "ca_cert": "",
                "monitors": [ { "type": "alpaca_safety_monitor", "name": "PPBA",
                                 "host": "localhost", "port": 11112, "scheme": "https" } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("an empty ca_cert must not be mistaken for a working one");
        assert_eq!(transport.status, Status::Fail);
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString { pointer, .. }] => {
                assert_eq!(pointer, "/ca_cert");
            }
            other => unreachable!("{other:?}"),
        }
    }

    /// A self-signed, auth-on rp at its default port — the state the
    /// provisioning pass leaves rp in.
    fn write_provisioned_rp(dir: &Path) {
        let hash = rp_auth::credentials::hash_password("x").unwrap();
        write_json(
            dir,
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/rp.pem", "key": "/pki/rp-key.pem" },
                "auth": { "username": "observatory", "password_hash": hash } } }),
        );
    }

    #[test]
    fn test_each_mcp_clients_url_of_rp_has_its_scheme_fixed_without_a_client_auth_check() {
        for (client, config, url_pointer) in [
            (
                "session-runner",
                serde_json::json!({ "mcp_server_url": "http://127.0.0.1:11115/mcp",
                                    "ca_cert": "/pki/ca.pem" }),
                "/mcp_server_url",
            ),
            (
                "calibrator-flats",
                serde_json::json!({ "mcp_server_url": "http://127.0.0.1:11115/mcp",
                                    "ca_cert": "/pki/ca.pem" }),
                "/mcp_server_url",
            ),
            (
                "focus-model",
                serde_json::json!({ "mcp_server_url": "http://127.0.0.1:11115/mcp",
                                    "ca_cert": "/pki/ca.pem" }),
                "/mcp_server_url",
            ),
            (
                "guide-darks",
                serde_json::json!({ "mcp_server_url": "http://127.0.0.1:11115/mcp",
                                    "ca_cert": "/pki/ca.pem" }),
                "/mcp_server_url",
            ),
            (
                "exposure-model",
                serde_json::json!({ "mcp_server_url": "http://127.0.0.1:11115/mcp",
                                    "ca_cert": "/pki/ca.pem" }),
                "/mcp_server_url",
            ),
            (
                "polar-align",
                serde_json::json!({ "mcp_server_url": "http://127.0.0.1:11115/mcp",
                                    "ca_cert": "/pki/ca.pem" }),
                "/mcp_server_url",
            ),
            (
                "planetarium-bridge",
                serde_json::json!({ "rp": { "mcp_server_url": "http://127.0.0.1:11115/mcp",
                                            "ca_cert": "/pki/ca.pem" } }),
                "/rp/mcp_server_url",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            write_provisioned_rp(dir.path());
            write_json(dir.path(), &format!("{client}.json"), config);
            let ctx = config_only_ctx(dir.path());
            let checks = client_target_joins(&ctx);
            let transport = checks
                .iter()
                .find(|c| c.name == "joins.client-transport")
                .unwrap_or_else(|| panic!("{client}'s http URL of rp must be reported"));
            assert_eq!(transport.service.as_deref(), Some(client));
            match &transport.fixes[..] {
                [crate::report::FixOp::SetString {
                    service,
                    pointer,
                    value,
                }] => {
                    assert_eq!(service, client);
                    assert_eq!(pointer, url_pointer);
                    assert_eq!(value, "https://127.0.0.1:11115/mcp");
                }
                other => unreachable!("{client}: {other:?}"),
            }
            // The shared `service_auth` pair is the provisioning pass's
            // to write, not a per-target credential.
            assert!(
                checks.iter().all(|c| c.name != "joins.client-auth"),
                "{client}: {checks:?}"
            );
        }
    }

    #[test]
    fn test_session_runner_events_url_is_joined_when_set() {
        let dir = tempfile::tempdir().unwrap();
        write_provisioned_rp(dir.path());
        write_json(
            dir.path(),
            "session-runner.json",
            serde_json::json!({ "mcp_server_url": "https://127.0.0.1:11115/mcp",
                                "events_url": "http://127.0.0.1:11115/api/events/subscribe",
                                "ca_cert": "/pki/ca.pem" }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("an http events_url of a TLS-on rp must be reported");
        assert!(
            transport.detail.contains("events_url uses http"),
            "{}",
            transport.detail
        );
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString { pointer, value, .. }] => {
                assert_eq!(pointer, "/events_url");
                assert_eq!(value, "https://127.0.0.1:11115/api/events/subscribe");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_an_mcp_client_with_no_url_of_rp_files_no_verdict() {
        let dir = tempfile::tempdir().unwrap();
        write_provisioned_rp(dir.path());
        // session-runner's URLs are optional; a null `events_url` derives
        // from `mcp_server_url`, so there is nothing of its own to judge.
        write_json(
            dir.path(),
            "session-runner.json",
            serde_json::json!({ "mcp_server_url": null, "events_url": null }),
        );
        write_json(dir.path(), "polar-align.json", serde_json::json!({}));
        let ctx = config_only_ctx(dir.path());
        assert!(
            client_target_joins(&ctx).is_empty(),
            "{:?}",
            client_target_joins(&ctx)
        );
    }

    #[test]
    fn test_the_bridge_flags_missing_ca_trust_for_a_self_signed_rp() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        write_provisioned_rp(dir.path());
        write_json(
            dir.path(),
            "planetarium-bridge.json",
            serde_json::json!({ "rp": { "mcp_server_url": "https://127.0.0.1:11115/mcp" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("a read-only run must report the bridge's missing CA trust");
        assert_eq!(transport.status, Status::Fail);
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "planetarium-bridge");
                assert_eq!(pointer, "/rp/ca_cert");
                assert!(
                    std::path::Path::new(value).ends_with("pki/ca.pem"),
                    "{value}"
                );
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_the_bridge_rp_ca_cert_already_present_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        write_provisioned_rp(dir.path());
        write_json(
            dir.path(),
            "planetarium-bridge.json",
            serde_json::json!({ "rp": { "mcp_server_url": "https://127.0.0.1:11115/mcp",
                                        "ca_cert": "/pki/ca.pem" } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(client_target_joins(&ctx).is_empty());
    }

    #[test]
    fn test_acme_loopback_mcp_server_url_moves_onto_rps_public_name() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "focus-model.json",
            serde_json::json!({ "mcp_server_url": "http://127.0.0.1:11115/mcp" }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = checks
            .iter()
            .find(|c| c.name == "joins.client-transport")
            .expect("scheme and hostname breaks must be reported");
        match &transport.fixes[..] {
            [crate::report::FixOp::SetString { pointer, value, .. }] => {
                assert_eq!(pointer, "/mcp_server_url");
                assert_eq!(value, "https://rp.pier1.example.com:11115/mcp");
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_sentinel_acme_target_needs_no_ca_trust() {
        // The post-flip end state, monitor shape: readable acme.json,
        // the target on the wildcard pair, the monitor on the public
        // name — nothing to say.
        let dir = tempfile::tempdir().unwrap();
        stage_pki(dir.path(), "s3cret-pw");
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112,
                "tls": { "cert": "/pki/acme-cert.pem", "key": "/pki/acme-key.pem" } } }),
        );
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 },
                "monitors": [ { "type": "alpaca_safety_monitor", "name": "PPBA",
                                 "host": "ppba-driver.pier1.example.com", "port": 11112,
                                 "scheme": "https" } ] }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(
            client_target_joins(&ctx).is_empty(),
            "a publicly-trusted wildcard needs no ca_cert"
        );
    }

    #[test]
    fn test_fake_mount_static_join_is_a_hard_failure() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "planetarium-bridge.json",
            serde_json::json!({ "server": { "port": 11126 },
                "device": { "unique_id": "bridge-uid" } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "equipment": { "mount": { "alpaca_url": "http://127.0.0.1:11126" } } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = fake_mount_join(&ctx);
        match &checks[..] {
            [check] => {
                assert_eq!(check.name, "joins.fake-mount");
                assert_eq!(check.status, Status::Fail);
                assert_eq!(check.service.as_deref(), Some("rp"));
                assert!(
                    check.detail.contains("planetarium-bridge"),
                    "{}",
                    check.detail
                );
                assert!(
                    check.fixes.is_empty(),
                    "not fixable by rewriting — {checks:?}"
                );
            }
            other => unreachable!("{other:?}"),
        }
    }

    #[test]
    fn test_fake_mount_join_is_silent_for_a_real_mount_target() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "planetarium-bridge.json",
            serde_json::json!({ "server": { "port": 11126 } }),
        );
        write_json(
            dir.path(),
            "gti-mount.json",
            serde_json::json!({ "server": { "port": 11117 } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "equipment": { "mount": { "alpaca_url": "http://127.0.0.1:11117" } } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(fake_mount_join(&ctx).is_empty());
    }

    #[test]
    fn test_fake_mount_join_skips_a_non_loopback_mount_url() {
        // A rig addresses services by host name, which the static join
        // does not resolve (it takes loopback hosts and, on an ACME
        // install, exact `<svc>.<domain>` names) — the UniqueID probe leg
        // owns this case (crate::aggregate).
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "planetarium-bridge.json",
            serde_json::json!({ "server": { "port": 11126 } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "equipment": { "mount": {
                    "alpaca_url": "https://planetarium-bridge.rig.example:11126" } } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(fake_mount_join(&ctx).is_empty());
    }

    // ---- ACME convergence ----

    /// The wildcard pair on disk — the stale-material checks' gate.
    fn stage_wildcard_pair(dir: &Path) {
        let pki = dir.join("pki");
        std::fs::create_dir_all(&pki).unwrap();
        std::fs::write(pki.join("acme-cert.pem"), "cert").unwrap();
        std::fs::write(pki.join("acme-key.pem"), "key").unwrap();
    }

    /// A context whose staged facts carry a DNS story.
    fn dns_ctx(config_dir: &Path, resolvable: &[&str]) -> Context {
        let facts: PlatformFacts = serde_json::from_value(serde_json::json!({
            "platform": "linux",
            "dns": { "resolvable": resolvable },
        }))
        .unwrap();
        Context::gather(config_dir.to_path_buf(), facts)
    }

    fn named<'a>(checks: &'a [Check], name: &str) -> Vec<&'a Check> {
        checks.iter().filter(|c| c.name == name).collect()
    }

    #[test]
    fn test_a_doctor_issued_tls_pointer_is_repointed_at_the_wildcard_pair() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_wildcard_pair(dir.path());
        let own = crate::provision::tls_block_value(dir.path(), "ppba-driver");
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112, "tls": own } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let stale = named(&checks, "tls.stale-selfsigned-pointer");
        let check = stale.first().unwrap();
        assert_eq!(check.status, Status::Fail);
        match &check.fixes[..] {
            [crate::report::FixOp::SetString {
                pointer: cert_pointer,
                value: cert,
                ..
            }, crate::report::FixOp::SetString {
                pointer: key_pointer,
                value: key,
                ..
            }] => {
                assert_eq!(cert_pointer, "/server/tls/cert");
                assert!(cert.ends_with("acme-cert.pem"), "{cert}");
                assert_eq!(key_pointer, "/server/tls/key");
                assert!(key.ends_with("acme-key.pem"), "{key}");
            }
            other => unreachable!("expected two SetString fixes, got {other:?}"),
        }
    }

    #[test]
    fn test_a_wildcard_tls_pointer_is_already_converged_and_silent() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_wildcard_pair(dir.path());
        let wildcard = crate::provision::acme_tls_block_value(dir.path()).unwrap();
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112, "tls": wildcard } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        assert!(named(&checks, "tls.stale-selfsigned-pointer").is_empty());
    }

    #[test]
    fn test_a_same_named_pair_outside_the_pki_tree_is_still_divergence() {
        // Converged is a path judgment, not the acme-cert.pem file-name
        // convention: a copy elsewhere is one renewal never rewrites, so
        // it quietly ages out.
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_wildcard_pair(dir.path());
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112, "tls": {
                "cert": "/operator/acme-cert.pem", "key": "/operator/acme-key.pem" } } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let stale = named(&checks, "tls.stale-selfsigned-pointer");
        let check = stale.first().unwrap();
        assert_eq!(check.status, Status::Warn);
        assert!(check.fixes.is_empty(), "{:?}", check.fixes);
    }

    #[test]
    fn test_a_hand_placed_tls_pointer_is_reported_without_a_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_wildcard_pair(dir.path());
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112, "tls": {
                "cert": "/operator/custom.pem", "key": "/operator/custom-key.pem" } } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let stale = named(&checks, "tls.stale-selfsigned-pointer");
        let check = stale.first().unwrap();
        assert_eq!(check.status, Status::Warn);
        assert!(check.fixes.is_empty(), "{:?}", check.fixes);
        assert!(check.detail.contains("operator intent"), "{}", check.detail);
        let suggestion = check.suggestion.as_deref().unwrap();
        assert!(suggestion.contains("acme-cert.pem"), "{suggestion}");
    }

    #[test]
    fn test_a_staging_acme_json_withholds_the_tls_repoint() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", true);
        stage_wildcard_pair(dir.path());
        let own = crate::provision::tls_block_value(dir.path(), "ppba-driver");
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112, "tls": own } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let stale = named(&checks, "tls.stale-selfsigned-pointer");
        let check = stale.first().unwrap();
        assert_eq!(check.status, Status::Warn);
        assert!(check.fixes.is_empty(), "{:?}", check.fixes);
        assert!(check.detail.contains("staging"), "{}", check.detail);
    }

    #[test]
    fn test_the_stale_material_checks_wait_for_the_wildcard_pair() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        let own = crate::provision::tls_block_value(dir.path(), "ppba-driver");
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112, "tls": own } }),
        );
        let doctor_ca =
            rusty_photon_tls::config::ca_cert_path(&crate::provision::absolute_pki_dir(dir.path()))
                .to_string_lossy()
                .into_owned();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 }, "ca_cert": doctor_ca }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        assert!(named(&checks, "tls.stale-selfsigned-pointer").is_empty());
        assert!(named(&checks, "tls.stale-ca-pin").is_empty());
    }

    #[test]
    fn test_a_doctor_written_ca_pin_gets_a_remove_key_fix() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_wildcard_pair(dir.path());
        let doctor_ca =
            rusty_photon_tls::config::ca_cert_path(&crate::provision::absolute_pki_dir(dir.path()))
                .to_string_lossy()
                .into_owned();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 }, "ca_cert": doctor_ca }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let pins = named(&checks, "tls.stale-ca-pin");
        let check = pins.first().unwrap();
        assert_eq!(check.status, Status::Fail);
        match &check.fixes[..] {
            [crate::report::FixOp::RemoveKey { service, pointer }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/ca_cert");
            }
            other => unreachable!("expected one RemoveKey fix, got {other:?}"),
        }
    }

    #[test]
    fn test_a_foreign_ca_pin_is_reported_without_a_fix() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_wildcard_pair(dir.path());
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 },
                                 "ca_cert": "/etc/ssl/corp-root.pem" }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let pins = named(&checks, "tls.stale-ca-pin");
        let check = pins.first().unwrap();
        assert_eq!(check.status, Status::Fail);
        assert!(check.fixes.is_empty(), "{:?}", check.fixes);
        let suggestion = check.suggestion.as_deref().unwrap();
        assert!(suggestion.contains("private CA"), "{suggestion}");
    }

    #[test]
    fn test_a_nested_ca_pin_is_judged_at_its_own_pointer() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_wildcard_pair(dir.path());
        let doctor_ca =
            rusty_photon_tls::config::ca_cert_path(&crate::provision::absolute_pki_dir(dir.path()))
                .to_string_lossy()
                .into_owned();
        write_json(
            dir.path(),
            "planetarium-bridge.json",
            serde_json::json!({ "server": { "port": 11126 },
                                 "rp": { "ca_cert": doctor_ca } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let pins = named(&checks, "tls.stale-ca-pin");
        let check = pins.first().unwrap();
        assert!(check.detail.contains("rp.ca_cert"), "{}", check.detail);
        match &check.fixes[..] {
            [crate::report::FixOp::RemoveKey { service, pointer }] => {
                assert_eq!(service, "planetarium-bridge");
                assert_eq!(pointer, "/rp/ca_cert");
            }
            other => unreachable!("expected one RemoveKey fix, got {other:?}"),
        }
    }

    #[test]
    fn test_a_ui_htmx_target_ca_pin_is_judged() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_wildcard_pair(dir.path());
        let doctor_ca =
            rusty_photon_tls::config::ca_cert_path(&crate::provision::absolute_pki_dir(dir.path()))
                .to_string_lossy()
                .into_owned();
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                                 "rp": { "base_url": "https://rp.pier1.example.com:11115",
                                          "ca_cert_path": doctor_ca } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let pins = named(&checks, "tls.stale-ca-pin");
        let check = pins.first().unwrap();
        match &check.fixes[..] {
            [crate::report::FixOp::RemoveKey { service, pointer }] => {
                assert_eq!(service, "ui-htmx");
                assert_eq!(pointer, "/rp/ca_cert_path");
            }
            other => unreachable!("expected one RemoveKey fix, got {other:?}"),
        }
    }

    #[test]
    fn test_a_ui_htmx_survey_camera_ca_pin_is_judged() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_wildcard_pair(dir.path());
        let doctor_ca =
            rusty_photon_tls::config::ca_cert_path(&crate::provision::absolute_pki_dir(dir.path()))
                .to_string_lossy()
                .into_owned();
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                                 "survey_camera": {
                                     "url": "https://sky-survey-camera.pier1.example.com:11116",
                                     "ca_cert_path": doctor_ca } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let pins = named(&checks, "tls.stale-ca-pin");
        let check = pins.first().unwrap();
        match &check.fixes[..] {
            [crate::report::FixOp::RemoveKey { service, pointer }] => {
                assert_eq!(service, "ui-htmx");
                assert_eq!(pointer, "/survey_camera/ca_cert_path");
            }
            other => unreachable!("expected one RemoveKey fix, got {other:?}"),
        }
    }

    #[test]
    fn test_a_staging_acme_json_downgrades_the_ca_pin() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", true);
        stage_wildcard_pair(dir.path());
        let doctor_ca =
            rusty_photon_tls::config::ca_cert_path(&crate::provision::absolute_pki_dir(dir.path()))
                .to_string_lossy()
                .into_owned();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 }, "ca_cert": doctor_ca }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let pins = named(&checks, "tls.stale-ca-pin");
        let check = pins.first().unwrap();
        assert_eq!(check.status, Status::Warn);
        assert!(check.fixes.is_empty(), "{:?}", check.fixes);
        assert!(check.detail.contains("staging"), "{}", check.detail);
    }

    /// rp dialing a plate-solver that serves a hand-placed pair over
    /// loopback https, with doctor's CA on disk and no pin on rp.
    fn stage_unpinned_rp_and_a_hand_placed_plate_solver(dir: &Path) {
        stage_pki(dir, "s3cret-pw");
        write_json(
            dir,
            "plate-solver.json",
            serde_json::json!({ "server": { "port": 11131,
                "tls": { "cert": "/operator/solver.pem", "key": "/operator/solver-key.pem" } } }),
        );
        write_json(
            dir,
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "plate_solver": { "url": "https://localhost:11131" } }),
        );
    }

    #[test]
    fn test_once_ca_pins_are_stale_the_ca_leg_names_the_target_instead_of_pinning() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_wildcard_pair(dir.path());
        stage_unpinned_rp_and_a_hand_placed_plate_solver(dir.path());
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = named(&checks, "joins.client-transport");
        let check = transport
            .first()
            .expect("the target's break must be reported");
        assert_eq!(check.status, Status::Fail);
        assert!(check.fixes.is_empty(), "{:?}", check.fixes);
        assert!(
            check.detail.contains("/operator/solver.pem"),
            "{}",
            check.detail
        );
        let suggestion = check.suggestion.as_deref().unwrap();
        assert!(
            suggestion.contains("plate-solver's server.tls"),
            "{suggestion}"
        );
        assert!(suggestion.contains("acme-cert.pem"), "{suggestion}");
    }

    #[test]
    fn test_a_scheme_fix_beside_a_target_break_names_both_steps() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_wildcard_pair(dir.path());
        stage_unpinned_rp_and_a_hand_placed_plate_solver(dir.path());
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 },
                "plate_solver": { "url": "http://localhost:11131" } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = named(&checks, "joins.client-transport");
        let check = transport.first().unwrap();
        match &check.fixes[..] {
            [crate::report::FixOp::SetString { pointer, value, .. }] => {
                assert_eq!(pointer, "/plate_solver/url");
                assert_eq!(value, "https://localhost:11131");
            }
            other => unreachable!("expected the scheme rewrite alone, got {other:?}"),
        }
        let suggestion = check.suggestion.as_deref().unwrap();
        assert!(
            suggestion.starts_with("run `doctor --fix` to align plate_solver.url's address"),
            "{suggestion}"
        );
        assert!(
            suggestion.contains("point plate-solver's server.tls"),
            "{suggestion}"
        );
    }

    #[test]
    fn test_under_the_staging_withholding_the_ca_leg_still_plans_the_pin() {
        // tls.stale-ca-pin removes nothing there and the fleet stays
        // self-signed, so the pin is what the client needs.
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", true);
        stage_wildcard_pair(dir.path());
        stage_unpinned_rp_and_a_hand_placed_plate_solver(dir.path());
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = named(&checks, "joins.client-transport");
        let check = transport.first().unwrap();
        match &check.fixes[..] {
            [crate::report::FixOp::SetString { pointer, .. }] => {
                assert_eq!(pointer, "/ca_cert");
            }
            other => unreachable!("expected the pin, got {other:?}"),
        }
        assert!(unflipped_targets(&ctx).is_empty());
    }

    #[test]
    fn test_before_the_wildcard_pair_lands_the_ca_leg_still_plans_the_pin() {
        // tls.stale-ca-pin waits for the pair too: until it lands, the pin
        // is what keeps rp talking to the still-self-signed fleet.
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_unpinned_rp_and_a_hand_placed_plate_solver(dir.path());
        let ctx = config_only_ctx(dir.path());
        let checks = client_target_joins(&ctx);
        let transport = named(&checks, "joins.client-transport");
        let check = transport.first().unwrap();
        match &check.fixes[..] {
            [crate::report::FixOp::SetString {
                service, pointer, ..
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/ca_cert");
            }
            other => unreachable!("expected the pin, got {other:?}"),
        }
        assert!(unflipped_targets(&ctx).is_empty());
    }

    #[test]
    fn test_unflipped_targets_names_each_dialed_target_with_its_clients() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        stage_wildcard_pair(dir.path());
        stage_unpinned_rp_and_a_hand_placed_plate_solver(dir.path());
        // rp itself is dialed too, but already serves the wildcard pair.
        let wildcard = crate::provision::acme_tls_block_value(dir.path()).unwrap();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115, "tls": wildcard },
                "plate_solver": { "url": "https://localhost:11131" } }),
        );
        write_json(
            dir.path(),
            "ui-htmx.json",
            serde_json::json!({ "server": { "port": 11120 },
                "rp": { "base_url": "https://rp.pier1.example.com:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        match &unflipped_targets(&ctx)[..] {
            [target] => {
                assert_eq!(target.service, "plate-solver");
                assert_eq!(target.cert, "/operator/solver.pem");
                assert_eq!(target.key, "/operator/solver-key.pem");
                assert_eq!(target.clients.iter().copied().collect::<Vec<_>>(), ["rp"]);
            }
            other => unreachable!("expected plate-solver alone, got {other:?}"),
        }
    }

    #[test]
    fn test_sentinels_missing_probe_domain_gets_the_domain_fix() {
        // Deliberately no wildcard pair: the probe-domain and
        // advertised-url writes do not wait for it.
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let rows = named(&checks, "sentinel.probe-domain");
        let check = rows.first().unwrap();
        assert_eq!(check.status, Status::Warn);
        match &check.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "sentinel");
                assert_eq!(pointer, "/probe_domain");
                assert_eq!(value, "pier1.example.com");
            }
            other => unreachable!("expected one SetString fix, got {other:?}"),
        }
    }

    #[test]
    fn test_a_present_probe_domain_is_operator_intent() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 },
                                 "probe_domain": "rig.example.net" }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(named(&acme_convergence(&ctx), "sentinel.probe-domain").is_empty());
    }

    #[test]
    fn test_a_staging_acme_json_withholds_the_probe_domain_write() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", true);
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let rows = named(&checks, "sentinel.probe-domain");
        let check = rows.first().unwrap();
        assert!(check.fixes.is_empty(), "{:?}", check.fixes);
        assert!(check.detail.contains("staging"), "{}", check.detail);
    }

    #[test]
    fn test_an_unusable_sentinel_config_gets_no_probe_domain_verdict() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        // Invalid JSON: nothing to write into.
        std::fs::write(dir.path().join("sentinel.json"), "{ not json").unwrap();
        let ctx = config_only_ctx(dir.path());
        assert!(named(&acme_convergence(&ctx), "sentinel.probe-domain").is_empty());
        // A view-shape error: config.known-blocks owns the diagnosis.
        write_json(
            dir.path(),
            "sentinel.json",
            serde_json::json!({ "server": { "port": 11114 },
                                 "operation_watchdog": { "operations": "not a map" } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(named(&acme_convergence(&ctx), "sentinel.probe-domain").is_empty());
    }

    #[test]
    fn test_rps_missing_advertised_url_gets_the_public_name_fix() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 4711 } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let rows = named(&checks, "server.advertised-url");
        let check = rows.first().unwrap();
        assert_eq!(check.status, Status::Warn);
        match &check.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "rp");
                assert_eq!(pointer, "/server/advertised_url");
                assert_eq!(value, "https://rp.pier1.example.com:4711");
            }
            other => unreachable!("expected one SetString fix, got {other:?}"),
        }
    }

    #[test]
    fn test_a_providers_missing_advertised_url_gets_its_public_name_fix() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "focus-model.json",
            serde_json::json!({ "server": { "port": 11173 },
                                 "mcp_server_url": "https://rp.pier1.example.com:11115/mcp" }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let rows = named(&checks, "server.advertised-url");
        let check = rows
            .iter()
            .find(|c| c.service.as_deref() == Some("focus-model"))
            .unwrap();
        assert_eq!(check.status, Status::Warn);
        assert!(check.detail.contains("does not start"), "{}", check.detail);
        match &check.fixes[..] {
            [crate::report::FixOp::SetString {
                service,
                pointer,
                value,
            }] => {
                assert_eq!(service, "focus-model");
                assert_eq!(pointer, "/server/advertised_url");
                assert_eq!(value, "https://focus-model.pier1.example.com:11173");
            }
            other => unreachable!("expected one SetString fix, got {other:?}"),
        }
    }

    #[test]
    fn test_a_core_service_is_not_asked_for_an_advertised_url() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "session-runner.json",
            serde_json::json!({ "server": { "port": 11171 } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(named(&acme_convergence(&ctx), "server.advertised-url")
            .iter()
            .all(|c| c.service.as_deref() != Some("session-runner")));
    }

    #[test]
    fn test_a_present_advertised_url_is_silent() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115,
                "advertised_url": "https://rp.pier1.example.com:11115" } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(named(&acme_convergence(&ctx), "server.advertised-url").is_empty());
    }

    #[test]
    fn test_a_missing_server_block_still_reports_the_advertised_url_gap() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(dir.path(), "rp.json", serde_json::json!({}));
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let rows = named(&checks, "server.advertised-url");
        let check = rows.first().unwrap();
        assert!(check.fixes.is_empty(), "{:?}", check.fixes);
        assert!(
            check.detail.contains("https://rp.pier1.example.com:11115"),
            "the catalog-default port names the derivable value: {}",
            check.detail
        );
        let suggestion = check.suggestion.as_deref().unwrap();
        assert!(suggestion.contains("server block"), "{suggestion}");
    }

    #[test]
    fn test_a_staging_acme_json_withholds_the_advertised_url_write() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", true);
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 } }),
        );
        let ctx = config_only_ctx(dir.path());
        let checks = acme_convergence(&ctx);
        let rows = named(&checks, "server.advertised-url");
        let check = rows.first().unwrap();
        assert!(check.fixes.is_empty(), "{:?}", check.fixes);
        assert!(check.detail.contains("staging"), "{}", check.detail);
    }

    #[test]
    fn test_dns_judgment_is_skipped_without_a_dns_story() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112 } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(ctx.facts.dns.is_none());
        assert!(dns_resolution(&ctx).is_empty());
    }

    #[test]
    fn test_all_resolving_public_names_report_ok() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112 } }),
        );
        let ctx = dns_ctx(dir.path(), &["ppba-driver.pier1.example.com"]);
        let checks = dns_resolution(&ctx);
        assert_eq!(checks.first().unwrap().status, Status::Ok);
    }

    #[test]
    fn test_unresolvable_public_names_fail_with_the_hosts_line() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112 } }),
        );
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 } }),
        );
        let ctx = dns_ctx(dir.path(), &["rp.pier1.example.com"]);
        let checks = dns_resolution(&ctx);
        let check = checks.first().unwrap();
        assert_eq!(check.status, Status::Fail);
        assert!(
            check.detail.contains("ppba-driver.pier1.example.com"),
            "{}",
            check.detail
        );
        let suggestion = check.suggestion.as_deref().unwrap();
        assert!(
            suggestion.contains("`127.0.0.1 ppba-driver.pier1.example.com`"),
            "the resolvable name must stay off the hosts line: {suggestion}"
        );
        assert!(suggestion.contains("/etc/hosts"), "{suggestion}");
    }

    #[test]
    fn test_dns_matching_is_case_insensitive() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112 } }),
        );
        let ctx = dns_ctx(dir.path(), &["PPBA-Driver.Pier1.Example.COM"]);
        assert_eq!(dns_resolution(&ctx).first().unwrap().status, Status::Ok);
    }

    #[test]
    fn test_an_unusable_rp_config_gets_no_advertised_url_verdict() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        // Invalid JSON: nothing to write into.
        std::fs::write(dir.path().join("rp.json"), "{ not json").unwrap();
        let ctx = config_only_ctx(dir.path());
        assert!(named(&acme_convergence(&ctx), "server.advertised-url").is_empty());
        // An unparseable server block: config.server-shape and
        // config.checks-skipped own the diagnosis.
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115, "bogus_key": 1 } }),
        );
        let ctx = config_only_ctx(dir.path());
        assert!(named(&acme_convergence(&ctx), "server.advertised-url").is_empty());
    }

    #[test]
    fn test_the_hosts_suggestion_names_the_windows_hosts_file_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112 } }),
        );
        let facts: PlatformFacts = serde_json::from_value(serde_json::json!({
            "platform": "windows",
            "dns": { "resolvable": [] },
        }))
        .unwrap();
        let ctx = Context::gather(dir.path().to_path_buf(), facts);
        let checks = dns_resolution(&ctx);
        let suggestion = checks.first().unwrap().suggestion.as_deref().unwrap();
        assert!(suggestion.contains(r"drivers\etc\hosts"), "{suggestion}");
    }

    #[test]
    fn test_a_staging_acme_json_downgrades_dns_to_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", true);
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112 } }),
        );
        let ctx = dns_ctx(dir.path(), &[]);
        let checks = dns_resolution(&ctx);
        let check = checks.first().unwrap();
        assert_eq!(check.status, Status::Warn);
        assert!(check.detail.contains("staging"), "{}", check.detail);
    }

    #[test]
    fn test_more_than_five_unresolvable_names_are_capped_in_the_detail() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        for service in [
            "ppba-driver",
            "qhy-focuser",
            "dsd-fp2",
            "rp",
            "sentinel",
            "ui-htmx",
        ] {
            write_json(
                dir.path(),
                &format!("{service}.json"),
                serde_json::json!({}),
            );
        }
        let ctx = dns_ctx(dir.path(), &[]);
        let checks = dns_resolution(&ctx);
        let check = checks.first().unwrap();
        assert!(check.detail.contains("and 1 more"), "{}", check.detail);
        let suggestion = check.suggestion.as_deref().unwrap();
        assert!(
            suggestion.contains("ui-htmx.pier1.example.com"),
            "the hosts line stays complete: {suggestion}"
        );
    }

    #[test]
    fn test_gather_dns_derives_only_participating_names() {
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112 } }),
        );
        let ctx = config_only_ctx(dir.path());
        let dns = gather_dns(&ctx, "pier1.example.com", |names| {
            assert_eq!(names, vec!["ppba-driver.pier1.example.com"]);
            names
        });
        assert_eq!(dns.resolvable, vec!["ppba-driver.pier1.example.com"]);
    }

    #[test]
    fn test_a_probe_run_without_acme_resolves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        write_json(
            dir.path(),
            "ppba-driver.json",
            serde_json::json!({ "server": { "port": 11112 } }),
        );
        let mut facts: PlatformFacts =
            serde_json::from_value(serde_json::json!({ "platform": "linux" })).unwrap();
        facts.probe_dns = true;
        let ctx = Context::gather(dir.path().to_path_buf(), facts);
        assert!(dns_resolution(&ctx).is_empty());
    }

    #[test]
    fn test_a_probe_run_with_no_participants_resolves_nothing() {
        // The (probe, no staged story) arm with nothing to derive: the
        // real resolver closure runs over zero names, so the test stays
        // deterministic without ever touching the network.
        let dir = tempfile::tempdir().unwrap();
        stage_acme(dir.path(), "pier1.example.com", false);
        let mut facts: PlatformFacts =
            serde_json::from_value(serde_json::json!({ "platform": "linux" })).unwrap();
        facts.probe_dns = true;
        let ctx = Context::gather(dir.path().to_path_buf(), facts);
        assert!(dns_resolution(&ctx).is_empty());
    }

    #[test]
    fn test_installed_without_config_exempts_config_gated_services() {
        // ppba-driver (self-defaulting) with no config blocks the flip;
        // sky-survey-camera (config-gated) with no config is its normal
        // disabled state and never does — the real-rig shape.
        let dir = tempfile::tempdir().unwrap();
        let facts: PlatformFacts = serde_json::from_value(serde_json::json!({
            "platform": "linux",
            "units": [
                { "name": "rusty-photon-ppba-driver" },
                { "name": "rusty-photon-sky-survey-camera" },
                { "name": "rusty-photon-rp" },
            ],
        }))
        .unwrap();
        write_json(
            dir.path(),
            "rp.json",
            serde_json::json!({ "server": { "port": 11115 } }),
        );
        let ctx = Context::gather(dir.path().to_path_buf(), facts);
        assert_eq!(ctx.installed_without_config(), vec!["ppba-driver"]);
    }

    #[test]
    fn test_resolve_all_on_host_is_deterministic_for_known_names() {
        // localhost resolves on every supported platform; an oversized
        // DNS label never does — deliberately not the empty string,
        // which Windows' getaddrinfo resolves to the local host. Both
        // answers come from the resolver stack itself, no network.
        let resolved = resolve_all_on_host(vec!["localhost".to_string(), "a".repeat(300)]);
        assert_eq!(resolved, vec!["localhost"]);
        let none = resolve_all_on_host(Vec::new());
        assert!(none.is_empty(), "{none:?}");
    }
}
