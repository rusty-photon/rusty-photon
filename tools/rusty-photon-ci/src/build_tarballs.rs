//! `cargo ci build-tarballs`: builds the per-service macOS arm64 tarballs the
//! Homebrew formulas point at (docs/packaging-macos.md), into
//! `dist/<version>/` with a `SHA256SUMS.txt`.
//!
//! 1. It stages the native SDKs in the cache ([`packaging::cache_dir`]):
//!    QHYCCD's static `libqhyccd.a`, which qhy-camera links, and the ZWO
//!    dylibs each zwo service links and ships, ASI's for zwo-camera and EAF's
//!    for zwo-focuser. The ZWO dylibs come from the commit
//!    `install-zwo-sdk` pins, with `@rpath/` install names already; the one
//!    change is the ASI dylib's libusb, which it loads by `@rpath` and which
//!    nothing on a Mac provides there, pointed at Homebrew's, which the
//!    formula depends on.
//! 2. It release-builds the services with two `@loader_path` rpaths, `../lib`
//!    for the Homebrew keg and `lib` for an unpacked tarball, uniform across
//!    the binaries. Each zwo service builds in a cargo run of its own: cargo
//!    unifies features within a run, so building them together would link
//!    both binaries to every ZWO SDK.
//! 3. With `--test`, it runs the unit tests of the code the binaries are
//!    built from, built as they are ([`packaging::unit_test_run`]), and stops
//!    at a failure before anything is packed.
//! 4. It writes the third-party notices beside the binaries
//!    ([`third_party_notices`]).
//! 5. It packs each service as `rusty-photon-<svc>`, with sentinel's doctor,
//!    each zwo service's dylib under `lib/` with the MIT license,
//!    session-runner's first-party workflow documents under `workflows/`, and
//!    in every tarball the third-party notices.
//!
//! svbony-camera has no macOS SDK, so no tarball ([`packaging::NO_MACOS_SDK`]).

use std::fs;
use std::path::{Path, PathBuf};

use crate::packaging::{self, io, qhy, Error};
use crate::process::{Cmd, Runner};
use crate::third_party_notices;

/// Homebrew's libusb on Apple Silicon.
///
/// qhy-camera links it and the ASI dylib
/// loads it, so this path ships inside that dylib: it is the target Mac's,
/// not the build host's, and `/opt/homebrew` is the one Homebrew prefix on
/// Apple Silicon. A host without it fails here rather than baking another
/// path into the artifact.
pub const LIBUSB: &str = "/opt/homebrew/opt/libusb";

/// Where the Xcode command line tools keep libclang, which bindgen finds
/// without `LIBCLANG_PATH`.
pub const CLT_LIBCLANG: &str = "/Library/Developer/CommandLineTools/usr/lib/libclang.dylib";

/// The two rpaths every binary gets.
const RUSTFLAGS: &str =
    "-C link-arg=-Wl,-rpath,@loader_path/../lib -C link-arg=-Wl,-rpath,@loader_path/lib";

/// What a build makes.
#[derive(Clone, Debug, Default)]
pub struct Request {
    /// Only these services. `None` builds every packaged one with a macOS SDK.
    pub services: Option<Vec<String>>,
    /// Download nothing: rebuild from the SDKs a previous run cached.
    pub skip_sdk_staging: bool,
    /// The version to stamp: the workspace's when `None`, or a nightly stamp
    /// on it.
    pub version: Option<String>,
    /// The unit tests of the code the binaries are built from too, built as
    /// they are ([`packaging::unit_test_run`]).
    pub test: bool,
}

/// The host's paths that a build reads, so the tests can stand in for a Mac.
#[derive(Clone, Debug)]
pub struct Host {
    /// [`LIBUSB`].
    pub libusb: PathBuf,
    /// [`CLT_LIBCLANG`].
    pub clt_libclang: PathBuf,
    /// The caller's `LIBCLANG_PATH`, if any.
    pub libclang_path: Option<String>,
    /// [`packaging::cache_dir`].
    pub cache: PathBuf,
}

impl Host {
    /// This machine's.
    #[must_use]
    pub fn this() -> Self {
        Self {
            libusb: PathBuf::from(LIBUSB),
            clt_libclang: PathBuf::from(CLT_LIBCLANG),
            libclang_path: std::env::var("LIBCLANG_PATH")
                .ok()
                .filter(|path| !path.is_empty()),
            cache: packaging::cache_dir(),
        }
    }
}

/// Fails unless this is an Apple Silicon Mac, the one macOS target, where
/// the tarballs are built and verified.
///
/// # Errors
///
/// On another OS or architecture.
pub fn check_host(os: &str, arch: &str) -> Result<(), String> {
    if os != "macos" {
        return Err(
            "the macOS packages are built and verified on macOS only (Linux ships .deb/.rpm — \
             `cargo ci build-packages`)"
                .to_owned(),
        );
    }
    if arch != "aarch64" {
        return Err("Intel macOS is not a target: the macOS packages are arm64 only".to_owned());
    }
    Ok(())
}

/// The environment the release builds need, beyond [`RUSTFLAGS`].
#[derive(Debug, Default)]
struct Staged {
    /// `QHYCCD_SDK_DIR`: where `libqhyccd.a` is.
    qhy: Option<PathBuf>,
    /// `ZWO_SDK_LIB_DIR`: the ZWO dylibs, also what the tarballs ship.
    zwo: Option<PathBuf>,
    /// `LIBCLANG_PATH`, when bindgen needs Homebrew's.
    libclang: Option<String>,
}

/// Stages the ZWO dylibs and returns their directory, and the
/// `LIBCLANG_PATH` bindgen needs when the host has no libclang of its own.
fn stage_zwo(
    runner: &mut impl Runner,
    root: &Path,
    host: &Host,
    dylibs: &[&str],
    offline: bool,
) -> Result<(PathBuf, Option<String>), Error> {
    // libzwo-sys's build script runs bindgen, which needs libclang: the
    // Xcode command line tools', which it finds itself, or Homebrew's llvm.
    let libclang = if host.libclang_path.is_none() && !host.clt_libclang.exists() {
        let llvm = runner.read(&Cmd::new("brew", &["--prefix", "llvm"]))?;
        let lib = Path::new(llvm.trim_end()).join("lib");
        if !lib.is_dir() {
            println!("Installing llvm via Homebrew (bindgen needs libclang)");
            runner.run(&Cmd::new("brew", &["install", "llvm"]))?;
        }
        Some(lib.to_string_lossy().into_owned())
    } else {
        None
    };

    let commit = packaging::sdk_ref(root, packaging::ZWO_MODULE)?;
    let dir = host.cache.join(format!("zwo-{commit}-mac_arm64"));
    fs::create_dir_all(&dir).map_err(io(&dir))?;
    for dylib in dylibs {
        let url = format!(
            "https://github.com/indilib/indi-3rdparty/raw/{commit}/libasi/mac_arm64/{dylib}.bin"
        );
        packaging::fetch(runner, &url, &dir.join(format!("{dylib}.dylib")), offline)?;
    }
    // A no-op once the cached copy is rewritten. EAF's dylib loads only
    // system frameworks.
    if dylibs.contains(&"libASICamera2") {
        let libusb = host.libusb.join("lib/libusb-1.0.0.dylib");
        let asi = dir.join("libASICamera2.dylib");
        runner.run(&Cmd::new(
            "install_name_tool",
            &[
                "-change",
                "@rpath/libusb-1.0.0.dylib",
                &libusb.to_string_lossy(),
                &asi.to_string_lossy(),
            ],
        ))?;
    }
    println!(
        "ZWO SDK dylibs (indi-3rdparty {commit}) staged: {}; ZWO_SDK_LIB_DIR={}",
        dylibs.join(" "),
        dir.display()
    );
    Ok((dir, libclang))
}

/// The cargo `command` ([`packaging::BUILD`] or [`packaging::UNIT_TESTS`])
/// over `packages`, with the rpaths and the staged SDKs.
fn cargo_release(staged: &Staged, root: &Path, command: &[&str], packages: &[String]) -> Cmd {
    let mut args = command.to_vec();
    args.extend(packages.iter().map(String::as_str));
    let mut cmd = packaging::rustflags(Cmd::new("cargo", &args).dir(root), RUSTFLAGS);
    if let Some(dir) = &staged.qhy {
        cmd = cmd.env("QHYCCD_SDK_DIR", &dir.to_string_lossy());
    }
    if let Some(dir) = &staged.zwo {
        cmd = cmd.env("ZWO_SDK_LIB_DIR", &dir.to_string_lossy());
    }
    if let Some(path) = &staged.libclang {
        cmd = cmd.env("LIBCLANG_PATH", path);
    }
    cmd
}

/// The tarball's name for `service` at `version`.
#[must_use]
pub fn tarball(service: &str, version: &str) -> String {
    format!("rusty-photon-{service}-{version}-aarch64-apple-darwin.tar.gz")
}

/// Packs `service`'s tarball into `dist`.
fn pack(
    runner: &mut impl Runner,
    root: &Path,
    staged: &Staged,
    service: &str,
    dist: &Path,
    version: &str,
) -> Result<(), Error> {
    println!("Packaging {service}");
    let release = root.join("target/release");
    let stage = tempfile::tempdir().map_err(io(&std::env::temp_dir()))?;
    let copy = |from: &Path, to: &Path| fs::copy(from, to).map(|_| ()).map_err(io(from));
    // Cargo's binary names stay; the tarball ships them renamed, as the deb
    // does.
    let mut contents = vec![format!("rusty-photon-{service}")];
    copy(
        &release.join(service),
        &stage.path().join(format!("rusty-photon-{service}")),
    )?;
    if service == "sentinel" {
        // The formula writes the renewal plist itself at install time.
        copy(
            &release.join("doctor"),
            &stage.path().join("rusty-photon-doctor"),
        )?;
        contents.push("rusty-photon-doctor".to_owned());
    }
    if let Some(dylib) = packaging::zwo_sdks(&[service.to_owned()]).first() {
        let zwo = staged.zwo.as_deref().unwrap_or_else(|| Path::new(""));
        let lib = stage.path().join("lib");
        fs::create_dir(&lib).map_err(io(&lib))?;
        copy(
            &zwo.join(format!("{dylib}.dylib")),
            &lib.join(format!("{dylib}.dylib")),
        )?;
        copy(
            &root.join(format!("services/{service}/pkg/ZWO-SDK-LICENSE.txt")),
            &stage.path().join("ZWO-SDK-LICENSE.txt"),
        )?;
        contents.extend(["lib".to_owned(), "ZWO-SDK-LICENSE.txt".to_owned()]);
    }
    if service == packaging::SESSION_RUNNER {
        // The formula installs the folder under the prefix's `share`.
        let folder = stage.path().join(packaging::WORKFLOWS_FOLDER);
        fs::create_dir(&folder).map_err(io(&folder))?;
        for name in packaging::workflows(root)? {
            copy(
                &root.join(packaging::WORKFLOWS).join(&name),
                &folder.join(&name),
            )?;
        }
        contents.push(packaging::WORKFLOWS_FOLDER.to_owned());
    }
    // The formula installs them in the keg's docdir.
    copy(
        &root.join(third_party_notices::OUT),
        &stage.path().join(third_party_notices::FILE_NAME),
    )?;
    contents.push(third_party_notices::FILE_NAME.to_owned());
    let out = dist.join(tarball(service, version));
    let out = out.to_string_lossy();
    let stage_arg = stage.path().to_string_lossy();
    let mut args = vec!["-czf", out.as_ref(), "-C", stage_arg.as_ref()];
    args.extend(contents.iter().map(String::as_str));
    // No AppleDouble `._*` entries in the tarballs.
    runner.run(&Cmd::new("tar", &args).env("COPYFILE_DISABLE", "1"))?;
    Ok(())
}

/// Builds the tarballs `request` asks for and returns the directory they are
/// in.
///
/// # Errors
///
/// When the version or a service is refused, an SDK cannot be staged, or a
/// command or file operation fails.
pub fn build(
    runner: &mut impl Runner,
    root: &Path,
    host: &Host,
    request: &Request,
) -> Result<PathBuf, Error> {
    let version = packaging::stamp(
        &packaging::workspace_version(root)?,
        request.version.as_deref(),
    )?;
    let packaged = packaging::packaged(root)?;
    let services = packaging::macos_services(&packaged, request.services.as_deref())?;
    if request.services.is_none() && packaged.iter().any(|svc| svc == packaging::NO_MACOS_SDK) {
        println!(
            "Skipping {}: no confirmed mac_arm64 SVBony SDK blob (indi-3rdparty ships mac64/Intel only)",
            packaging::NO_MACOS_SDK
        );
    }
    let needs_qhy = services.iter().any(|service| service == "qhy-camera");
    let dylibs = packaging::zwo_sdks(&services);

    if (needs_qhy || dylibs.contains(&"libASICamera2"))
        && !host.libusb.join("lib/libusb-1.0.0.dylib").exists()
    {
        println!("Installing libusb via Homebrew");
        runner.run(&Cmd::new("brew", &["install", "libusb"]))?;
        if !host.libusb.join("lib/libusb-1.0.0.dylib").exists() {
            return Err(Error::Io {
                path: host.libusb.display().to_string(),
                source: std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "libusb did not land here — a default-prefix (/opt/homebrew) Homebrew is \
                     required, as the path ships inside the zwo dylib",
                ),
            });
        }
    }

    fs::create_dir_all(&host.cache).map_err(io(&host.cache))?;
    let mut staged = Staged::default();
    if needs_qhy {
        staged.qhy = Some(packaging::stage_qhy(
            runner,
            &host.cache,
            &qhy::mac_archive(),
            qhy::SHA256_MAC_ARM64,
            &format!("qhy-sdk-{}-mac-arm64", qhy::VERSION),
            request.skip_sdk_staging,
        )?);
    }
    if !dylibs.is_empty() {
        let (dir, libclang) = stage_zwo(runner, root, host, &dylibs, request.skip_sdk_staging)?;
        staged.zwo = Some(dir);
        staged.libclang = libclang;
    }

    for packages in packaging::cargo_runs(&services) {
        println!("Building release binaries: {}", packages.join(" "));
        runner.run(&cargo_release(&staged, root, packaging::BUILD, &packages))?;
    }
    if request.test {
        let crates = packaging::unit_tests(runner, root, &services)?;
        println!("Testing the shipped code in release: {}", crates.join(" "));
        runner.run(&packaging::without_sdk_link(cargo_release(
            &staged,
            root,
            packaging::UNIT_TESTS,
            &crates,
        )))?;
    }
    for binary in &packaging::binaries(&services) {
        let path = root.join("target/release").join(binary);
        runner.run(&Cmd::new("strip", &[&path.to_string_lossy()]))?;
    }
    third_party_notices::generate(runner, root, None)?;

    let dist = root.join("dist").join(&version);
    fs::create_dir_all(&dist).map_err(io(&dist))?;
    for service in &services {
        pack(runner, root, &staged, service, &dist, &version)?;
    }
    packaging::write_sums(&dist, &[".tar.gz"])?;
    Ok(dist)
}

// The tools run on a Mac; their tests compare Unix paths.
#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::process::{Fake, Script};

    const REF: &str = "b0802f28055b67aa6a99580d260c3bb4c27eba4b";

    /// A repository and a Mac: `services` packaged, svbony-camera too, each
    /// with a release binary, the third-party notices beside them, the ZWO
    /// module's pin, a cached SDK of each kind, Homebrew's libusb and the
    /// Xcode libclang.
    struct Fixture {
        root: tempfile::TempDir,
        host: Host,
        mac_dir: tempfile::TempDir,
    }

    fn fixture(services: &[&str]) -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let r = root.path();
        fs::write(
            r.join("Cargo.toml"),
            "[workspace]\nmembers = []\n\n[workspace.package]\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::create_dir_all(r.join("target/release")).unwrap();
        for service in services.iter().chain(&["svbony-camera"]) {
            fs::create_dir_all(r.join("services").join(service).join("pkg")).unwrap();
            fs::write(r.join("target/release").join(service), service).unwrap();
        }
        fs::write(r.join("target/release/doctor"), "doctor").unwrap();
        // The fake cargo-about writes nothing.
        fs::write(r.join(third_party_notices::OUT), "notices").unwrap();
        for service in ["zwo-camera", "zwo-focuser"] {
            if services.contains(&service) {
                let license = r
                    .join("services")
                    .join(service)
                    .join("pkg/ZWO-SDK-LICENSE.txt");
                fs::write(license, "MIT").unwrap();
            }
        }
        let module = r.join(packaging::ZWO_MODULE);
        fs::create_dir_all(module.parent().unwrap()).unwrap();
        fs::write(&module, format!("export const REF = '{REF}';\n")).unwrap();

        let mac = tempfile::tempdir().unwrap();
        let m = mac.path();
        let cache = m.join("cache");
        let qhy = cache.join(format!(
            "qhy-sdk-{v}-mac-arm64/sdk_mac_arm_{v}/lib",
            v = qhy::VERSION
        ));
        fs::create_dir_all(&qhy).unwrap();
        fs::write(qhy.join("libqhyccd.a"), "a").unwrap();
        let zwo = cache.join(format!("zwo-{REF}-mac_arm64"));
        fs::create_dir_all(&zwo).unwrap();
        for dylib in ["libASICamera2", "libEAFFocuser"] {
            fs::write(zwo.join(format!("{dylib}.dylib")), dylib).unwrap();
        }
        fs::create_dir_all(m.join("libusb/lib")).unwrap();
        fs::write(m.join("libusb/lib/libusb-1.0.0.dylib"), "usb").unwrap();
        fs::write(m.join("libclang.dylib"), "clang").unwrap();
        let host = Host {
            libusb: m.join("libusb"),
            clt_libclang: m.join("libclang.dylib"),
            libclang_path: None,
            cache,
        };
        Fixture {
            root,
            host,
            mac_dir: mac,
        }
    }

    /// The commands, with the fixture's paths shortened to `<root>` and
    /// `<mac>`, and the tar stage directories to `<stage>`.
    fn lines(runner: &Fake, fixture: &Fixture) -> Vec<String> {
        let root = fixture.root.path().display().to_string();
        let mac = fixture.mac_dir.path().display().to_string();
        runner
            .ran
            .iter()
            .map(|cmd| {
                let mut cmd = cmd.clone();
                if cmd.program == "tar" && cmd.args.first().is_some_and(|arg| arg == "-czf") {
                    cmd.args[3] = "<stage>".to_owned();
                }
                cmd.to_string()
                    .replace(&root, "<root>")
                    .replace(&mac, "<mac>")
            })
            .collect()
    }

    const ENV: &str = "RUSTFLAGS=-C link-arg=-Wl,-rpath,@loader_path/../lib -C link-arg=-Wl,-rpath,@loader_path/lib";

    /// What `cargo about --version` prints at the pin.
    const ABOUT: &str = "cargo-about 0.9.3\n";

    /// The `cargo metadata` output that names the fixture's
    /// [`third_party_notices::fake::workspace`], which also writes the notices
    /// cargo-about would.
    fn metadata(fixture: &Fixture) -> String {
        third_party_notices::fake::workspace(fixture.root.path())
    }

    /// A runner whose cargo-about is at the pin and whose `cargo metadata`
    /// answers [`metadata`].
    fn notices(fixture: &Fixture) -> Fake {
        Fake::answering(&[ABOUT, &metadata(fixture)])
    }

    /// `script`, answering `cargo metadata` as [`notices`] does.
    fn with_metadata(script: Script, fixture: &Fixture) -> Script {
        let metadata = metadata(fixture);
        script.on("cargo metadata", move || Ok(metadata.clone()))
    }

    #[test]
    fn builds_and_packs_every_packaged_service_but_svbony_camera() {
        let fixture = fixture(&[
            "filemonitor",
            "qhy-camera",
            "sentinel",
            "zwo-camera",
            "zwo-focuser",
        ]);
        let mut runner = notices(&fixture);
        let dist = build(
            &mut runner,
            fixture.root.path(),
            &fixture.host,
            &Request::default(),
        )
        .unwrap();
        assert_eq!(dist, fixture.root.path().join("dist/0.1.0"));
        let qhy = format!(
            "QHYCCD_SDK_DIR=<mac>/cache/qhy-sdk-{v}-mac-arm64/sdk_mac_arm_{v}/lib",
            v = qhy::VERSION
        );
        let zwo = format!("ZWO_SDK_LIB_DIR=<mac>/cache/zwo-{REF}-mac_arm64");
        let tar = |svc: &str, contents: &str| {
            format!(
                "COPYFILE_DISABLE=1 tar -czf <root>/dist/0.1.0/rusty-photon-{svc}-0.1.0-aarch64-apple-darwin.tar.gz -C <stage> {contents}"
            )
        };
        assert_eq!(
            lines(&runner, &fixture),
            [
                format!(
                    "install_name_tool -change @rpath/libusb-1.0.0.dylib <mac>/libusb/lib/libusb-1.0.0.dylib <mac>/cache/zwo-{REF}-mac_arm64/libASICamera2.dylib"
                ),
                format!(
                    "{ENV} {qhy} {zwo} cargo build --release -p filemonitor -p qhy-camera \
                     -p sentinel -p doctor"
                ),
                format!("{ENV} {qhy} {zwo} cargo build --release -p zwo-camera"),
                format!("{ENV} {qhy} {zwo} cargo build --release -p zwo-focuser"),
                "strip <root>/target/release/filemonitor".to_owned(),
                "strip <root>/target/release/qhy-camera".to_owned(),
                "strip <root>/target/release/sentinel".to_owned(),
                "strip <root>/target/release/zwo-camera".to_owned(),
                "strip <root>/target/release/zwo-focuser".to_owned(),
                "strip <root>/target/release/doctor".to_owned(),
                "cargo about --version".to_owned(),
                "cargo fetch --locked".to_owned(),
                "cargo about generate --workspace --offline --locked --fail -c about.toml \
                 packaging/third-party-notices.hbs \
                 -o <root>/target/release/THIRD-PARTY-NOTICES.txt"
                    .to_owned(),
                "cargo metadata --format-version 1 --locked".to_owned(),
                tar("filemonitor", "rusty-photon-filemonitor THIRD-PARTY-NOTICES.txt"),
                tar("qhy-camera", "rusty-photon-qhy-camera THIRD-PARTY-NOTICES.txt"),
                tar(
                    "sentinel",
                    "rusty-photon-sentinel rusty-photon-doctor THIRD-PARTY-NOTICES.txt",
                ),
                tar(
                    "zwo-camera",
                    "rusty-photon-zwo-camera lib ZWO-SDK-LICENSE.txt THIRD-PARTY-NOTICES.txt",
                ),
                tar(
                    "zwo-focuser",
                    "rusty-photon-zwo-focuser lib ZWO-SDK-LICENSE.txt THIRD-PARTY-NOTICES.txt",
                ),
            ]
        );
        let builds: Vec<&Cmd> = runner
            .ran
            .iter()
            .filter(|cmd| cmd.args.first().is_some_and(|arg| arg == "build"))
            .collect();
        assert_eq!(builds.len(), 3);
        for cmd in builds {
            assert_eq!(cmd.env_remove, ["CARGO_ENCODED_RUSTFLAGS"]);
        }
        assert!(dist.join("SHA256SUMS.txt").is_file());
    }

    /// What the unit-test run sets, so it links no SDK.
    const SKIP: &str = "QHYCCD_SKIP_NATIVE_LINK=1 SVBONY_SKIP_NATIVE_LINK=1 ZWO_SKIP_NATIVE_LINK=1";

    /// With `--test`, the unit tests of the shipped code run once the
    /// binaries are built, with the builds' rpaths and no SDK linked, before
    /// anything is stripped or packed.
    #[test]
    fn tests_the_shipped_code_in_release_after_the_builds() {
        let fixture = fixture(&["filemonitor", "zwo-camera"]);
        let graph = packaging::fake::graph(&[
            ("filemonitor", &[("rusty-photon-config", None)]),
            ("rusty-photon-config", &[]),
            ("zwo-camera", &[("zwo-rs", None)]),
            ("zwo-rs", &[]),
            ("bdd-infra", &[]),
        ]);
        let mut runner = Fake::answering(&[&graph, ABOUT, &metadata(&fixture)]);
        let request = Request {
            test: true,
            ..Request::default()
        };
        build(&mut runner, fixture.root.path(), &fixture.host, &request).unwrap();
        let zwo = format!("ZWO_SDK_LIB_DIR=<mac>/cache/zwo-{REF}-mac_arm64");
        let lines = lines(&runner, &fixture);
        let built = lines
            .iter()
            .position(|line| line.ends_with("cargo build --release -p zwo-camera"))
            .unwrap();
        assert_eq!(
            lines[built + 1..=built + 3],
            [
                "cargo metadata --format-version 1 --locked".to_owned(),
                format!(
                    "{ENV} {zwo} {SKIP} cargo test --release --lib --bins -p filemonitor \
                     -p rusty-photon-config -p zwo-camera -p zwo-rs"
                ),
                "strip <root>/target/release/filemonitor".to_owned(),
            ]
        );
        assert_eq!(
            runner.ran[built + 2].env_remove,
            ["CARGO_ENCODED_RUSTFLAGS"]
        );
    }

    #[test]
    fn stages_nothing_a_service_list_does_not_need() {
        let fixture = fixture(&["filemonitor", "qhy-camera"]);
        let request = Request {
            services: Some(vec!["filemonitor".to_owned()]),
            ..Request::default()
        };
        let mut runner = notices(&fixture);
        build(&mut runner, fixture.root.path(), &fixture.host, &request).unwrap();
        let lines = lines(&runner, &fixture);
        assert_eq!(
            lines[0],
            format!("{ENV} cargo build --release -p filemonitor")
        );
        // The build, the strip, the notices' four steps and the tar.
        assert_eq!(lines.len(), 7, "{lines:?}");
    }

    #[test]
    fn stamps_a_nightly_version_and_refuses_another() {
        let fixture = fixture(&["filemonitor"]);
        let nightly = "0.1.0+nightly.202610220507.gabc1234";
        let request = Request {
            version: Some(nightly.to_owned()),
            ..Request::default()
        };
        let dist = build(
            &mut notices(&fixture),
            fixture.root.path(),
            &fixture.host,
            &request,
        )
        .unwrap();
        assert_eq!(dist, fixture.root.path().join("dist").join(nightly));
        let request = Request {
            version: Some("0.2.0".to_owned()),
            ..Request::default()
        };
        let error = build(
            &mut Fake::default(),
            fixture.root.path(),
            &fixture.host,
            &request,
        )
        .unwrap_err();
        assert!(matches!(error, Error::BadVersion { .. }), "{error}");
    }

    #[test]
    fn refuses_svbony_camera() {
        let fixture = fixture(&["filemonitor"]);
        let request = Request {
            services: Some(vec!["svbony-camera".to_owned()]),
            ..Request::default()
        };
        let error = build(
            &mut Fake::default(),
            fixture.root.path(),
            &fixture.host,
            &request,
        )
        .unwrap_err();
        assert!(matches!(error, Error::NoMacosSdk), "{error}");
    }

    #[test]
    fn downloads_an_uncached_zwo_dylib_from_the_pinned_commit() {
        let fixture = fixture(&["zwo-focuser"]);
        let cached = fixture
            .host
            .cache
            .join(format!("zwo-{REF}-mac_arm64/libEAFFocuser.dylib"));
        fs::remove_file(&cached).unwrap();
        // The fake curl writes nothing, so the rename after it fails: what
        // matters here is the URL it was given.
        let mut runner = Fake::default();
        build(
            &mut runner,
            fixture.root.path(),
            &fixture.host,
            &Request::default(),
        )
        .unwrap_err();
        let lines = lines(&runner, &fixture);
        assert_eq!(
            lines,
            [format!(
                "curl -fL -o <mac>/cache/zwo-{REF}-mac_arm64/libEAFFocuser.dylib.part \
                 --no-progress-meter --connect-timeout 30 --speed-limit 100000 --speed-time 30 --retry 5 --retry-all-errors https://github.com/indilib/indi-3rdparty/raw/{REF}/libasi/mac_arm64/libEAFFocuser.bin"
            )]
        );
    }

    #[test]
    fn refuses_to_download_when_told_to_stay_offline() {
        let fixture = fixture(&["qhy-camera"]);
        fs::remove_dir_all(
            fixture
                .host
                .cache
                .join(format!("qhy-sdk-{}-mac-arm64", qhy::VERSION)),
        )
        .unwrap();
        let request = Request {
            skip_sdk_staging: true,
            ..Request::default()
        };
        let mut runner = Fake::default();
        let error = build(&mut runner, fixture.root.path(), &fixture.host, &request).unwrap_err();
        assert!(
            error.to_string().contains("--skip-sdk-staging set"),
            "{error}"
        );
        assert!(runner.ran.is_empty(), "{:?}", runner.lines());
    }

    #[test]
    fn refuses_a_qhy_archive_with_the_wrong_sha256() {
        let fixture = fixture(&["qhy-camera"]);
        fs::remove_dir_all(
            fixture
                .host
                .cache
                .join(format!("qhy-sdk-{}-mac-arm64", qhy::VERSION)),
        )
        .unwrap();
        let archive = qhy::mac_archive();
        fs::write(fixture.host.cache.join(archive), "not the archive").unwrap();
        let mut runner = Fake::default();
        let error = build(
            &mut runner,
            fixture.root.path(),
            &fixture.host,
            &Request::default(),
        )
        .unwrap_err();
        assert!(matches!(error, Error::Sha256Mismatch { .. }), "{error}");
        assert!(runner.ran.is_empty(), "{:?}", runner.lines());
    }

    #[test]
    fn installs_libusb_through_homebrew_and_fails_when_it_lands_elsewhere() {
        let fixture = fixture(&["qhy-camera"]);
        fs::remove_file(fixture.host.libusb.join("lib/libusb-1.0.0.dylib")).unwrap();
        let mut runner = Fake::default();
        let error = build(
            &mut runner,
            fixture.root.path(),
            &fixture.host,
            &Request::default(),
        )
        .unwrap_err();
        assert_eq!(runner.lines(), ["brew install libusb"]);
        assert!(
            error
                .to_string()
                .contains("default-prefix (/opt/homebrew) Homebrew"),
            "{error}"
        );
    }

    #[test]
    fn takes_homebrews_libclang_when_the_host_has_none() {
        let fixture = fixture(&["zwo-focuser"]);
        let host = Host {
            clt_libclang: fixture.host.cache.join("absent"),
            ..fixture.host.clone()
        };
        let llvm = fixture.mac_dir.path().join("llvm");
        fs::create_dir_all(llvm.join("lib")).unwrap();
        let mut runner =
            Fake::answering(&[&format!("{}\n", llvm.display()), ABOUT, &metadata(&fixture)]);
        build(&mut runner, fixture.root.path(), &host, &Request::default()).unwrap();
        let lines = lines(&runner, &fixture);
        assert_eq!(lines[0], "brew --prefix llvm");
        assert!(
            lines[1].contains("LIBCLANG_PATH=<mac>/llvm/lib "),
            "{lines:?}"
        );
    }

    #[test]
    fn packs_each_binary_under_its_package_name() {
        let fixture = fixture(&["sentinel"]);
        let mut runner = notices(&fixture);
        build(
            &mut runner,
            fixture.root.path(),
            &fixture.host,
            &Request::default(),
        )
        .unwrap();
        // The stage is gone with the run; tar was handed its contents.
        let tar = runner.ran.iter().find(|cmd| cmd.program == "tar").unwrap();
        assert_eq!(
            tar.args[4..],
            [
                "rusty-photon-sentinel",
                "rusty-photon-doctor",
                "THIRD-PARTY-NOTICES.txt"
            ]
        );
    }

    /// Every tarball carries the notices the build wrote beside the
    /// binaries, with the verbatim license files appended.
    #[test]
    fn packs_the_third_party_notices_in_every_tarball() {
        let fixture = fixture(&["filemonitor", "rp"]);
        let packed = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = std::rc::Rc::clone(&packed);
        // The stage is gone with the run, so tar's run reads it.
        let script = Script::default()
            .on("cargo about --version", || Ok(ABOUT.to_owned()))
            .on_cmd("tar", move |cmd| {
                let notices = Path::new(&cmd.args[3]).join("THIRD-PARTY-NOTICES.txt");
                seen.borrow_mut().push(fs::read_to_string(notices).unwrap());
                Ok(String::new())
            });
        let mut runner = with_metadata(script, &fixture);
        // What cargo-about wrote.
        fs::write(
            fixture.root.path().join(third_party_notices::OUT),
            "the licenses",
        )
        .unwrap();
        build(
            &mut runner,
            fixture.root.path(),
            &fixture.host,
            &Request::default(),
        )
        .unwrap();
        let packed = packed.borrow();
        assert_eq!(packed.len(), 2);
        for notices in packed.iter() {
            assert!(
                notices.starts_with("the licenses\n")
                    && notices.contains("LICENSE FILES REPRODUCED VERBATIM"),
                "{notices}"
            );
        }

        // A build whose cargo-about wrote none packs nothing.
        let metadata = metadata(&fixture);
        fs::remove_file(fixture.root.path().join(third_party_notices::OUT)).unwrap();
        let error = build(
            &mut Fake::answering(&[ABOUT, &metadata]),
            fixture.root.path(),
            &fixture.host,
            &Request::default(),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("THIRD-PARTY-NOTICES.txt"),
            "{error}"
        );
    }

    #[test]
    fn packs_session_runners_workflow_documents_beside_its_binary() {
        let fixture = fixture(&["session-runner"]);
        let workflows = fixture.root.path().join(packaging::WORKFLOWS);
        fs::create_dir_all(&workflows).unwrap();
        for name in ["deep_sky.json", "sky_flat.json"] {
            fs::write(workflows.join(name), name).unwrap();
        }
        fs::write(workflows.join("README.md"), "").unwrap();
        let staged = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = std::rc::Rc::clone(&staged);
        // The stage is gone with the run, so tar's run reads it.
        let script = Script::default().on_cmd("tar", move |cmd| {
            let folder = Path::new(&cmd.args[3]).join("workflows");
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                seen.borrow_mut()
                    .push((name, fs::read_to_string(&path).unwrap()));
            }
            Ok(String::new())
        });
        let mut runner = with_metadata(script, &fixture);
        build(
            &mut runner,
            fixture.root.path(),
            &fixture.host,
            &Request::default(),
        )
        .unwrap();
        let tar = runner
            .lines
            .iter()
            .find(|line| line.contains("tar "))
            .unwrap();
        assert!(
            tar.ends_with(" rusty-photon-session-runner workflows THIRD-PARTY-NOTICES.txt"),
            "{tar}"
        );
        let mut staged = staged.borrow().clone();
        staged.sort();
        assert_eq!(
            staged,
            [
                ("deep_sky.json".to_owned(), "deep_sky.json".to_owned()),
                ("sky_flat.json".to_owned(), "sky_flat.json".to_owned()),
            ]
        );
    }

    #[test]
    fn refuses_another_host() {
        check_host("macos", "aarch64").unwrap();
        assert!(check_host("linux", "aarch64")
            .unwrap_err()
            .contains("on macOS only"));
        assert!(check_host("macos", "x86_64")
            .unwrap_err()
            .contains("arm64 only"));
    }
}
