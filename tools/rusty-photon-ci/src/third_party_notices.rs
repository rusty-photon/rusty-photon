//! `cargo ci third-party-notices`: writes `THIRD-PARTY-NOTICES.txt`.
//!
//! The file holds the licenses of the third-party crates the Rusty Photon
//! binaries are built from, and every package installs it (docs/packaging.md
//! § Third-party notices).
//!
//! `cargo ci build-packages`, `build-msi` and `build-tarballs` write it
//! after their release build, beside the binaries. A pull request that
//! changes `Cargo.lock`, the configuration, the template or this tool runs it
//! alone (`.github/workflows/third-party-notices.yml`), so a crate whose
//! license is not accepted fails that pull request rather than a nightly.
//!
//! 1. It installs cargo-about at [`CARGO_ABOUT_VERSION`] when `cargo about
//!    --version` fails or names another version: the file is that release's
//!    reading of the crates' license files.
//! 2. It fetches every crate `Cargo.lock` pins, for every target. cargo-about
//!    reads the license files of the crates every shipped target links, and a
//!    release build fetches only those its own host links.
//! 3. It runs cargo-about over the workspace with the root's [`CONFIG`] and
//!    [`TEMPLATE`]: offline, so the file depends on the lock and on no answer
//!    from the network, and with `--fail`, so a crate whose license
//!    expression the configuration's `accepted` list cannot satisfy fails the
//!    run.
//! 4. It appends the license files of the crates in [`VERBATIM`], as they
//!    ship them, every version `cargo metadata` lists, and fails when one of
//!    those crates has left the graph or a version lacks one of its files, so
//!    the list cannot go stale unseen.

use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::packaging::{io, Error};
use crate::process::{Cmd, Runner};

/// Crates whose license files the notices reproduce verbatim at their end.
///
/// Each carries text cargo-about's output lacks. cargo-about cannot split a
/// file that combines several licenses: it shows
/// a generic text for each in its place, with no copyright notice, or with a
/// `<year> <owner>` placeholder for one. A clarification in `about.toml`
/// would split the file, but it holds a checksum of it, and stops applying,
/// without a word, at the crate's next release.
pub const VERBATIM: &[(&str, &[&str])] = &[
    // AWS-LC's, BoringSSL's (Google's), the OpenSSL Project's, SSLeay's (Eric
    // Young's) and mlkem-native's notices, in one file.
    ("aws-lc-sys", &["LICENSE"]),
    // Its Apache-2.0 and ISC texts under one SPDX line, in one file.
    ("aws-lc-rs", &["LICENSE"]),
    // ring's own ISC notice, the Apache-2.0 text of the code it takes from
    // BoringSSL, and the index file that says which applies where.
    (
        "ring",
        &["LICENSE", "LICENSE-BoringSSL", "LICENSE-other-bits"],
    ),
    // The NumFOCUS Foundation's BSD-3 notice for ERFA, the C library its
    // build compiles into the binary, which its own `MIT OR Apache-2.0`
    // leaves out.
    ("erfars", &["LICENSE-ERFA.txt"]),
];

/// The rule between the sections of the notices, as the template draws it.
const RULE: &str =
    "================================================================================";

/// The rule under a section's heading, as the template draws it.
const UNDERLINE: &str =
    "--------------------------------------------------------------------------------";

/// A version of a crate in the graph, and the directory its sources are in.
struct Version {
    version: String,
    dir: PathBuf,
}

/// Every version of `krate` that the `cargo metadata` output `metadata`
/// lists, in order.
fn versions(metadata: &Value, krate: &str) -> Result<Vec<Version>, Error> {
    let packages = metadata
        .get("packages")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Metadata {
            reason: "no `packages` array".to_owned(),
        })?;
    let mut versions = Vec::new();
    for package in packages {
        if package.get("name").and_then(Value::as_str) != Some(krate) {
            continue;
        }
        let field = |name: &str| {
            package
                .get(name)
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Metadata {
                    reason: format!("{krate} has no `{name}`"),
                })
        };
        let manifest = Path::new(field("manifest_path")?);
        versions.push(Version {
            version: field("version")?.to_owned(),
            dir: manifest.parent().map_or_default(Path::to_path_buf),
        });
    }
    versions.sort_by(|a, b| (&a.version, &a.dir).cmp(&(&b.version, &b.dir)));
    Ok(versions)
}

/// The appendix: each file of each crate in `verbatim`, of every version the
/// `cargo metadata` output `metadata` lists, as the crate ships it.
///
/// # Errors
///
/// When the output is not cargo metadata's, a crate is no longer in it, or a
/// version lacks a file.
fn appendix(metadata: &str, verbatim: &[(&str, &[&str])]) -> Result<String, Error> {
    let metadata: Value = serde_json::from_str(metadata).map_err(|error| Error::Metadata {
        reason: error.to_string(),
    })?;
    let mut text = format!(
        "\n{RULE}\nLICENSE FILES REPRODUCED VERBATIM\n{RULE}\n\
         Some crates combine several licenses, and their copyright notices, in\n\
         files the license texts above cannot split. Those files follow, each as\n\
         its crate ships it.\n"
    );
    for (krate, files) in verbatim {
        let versions = versions(&metadata, krate)?;
        if versions.is_empty() {
            return Err(Error::VerbatimGone {
                krate: (*krate).to_owned(),
            });
        }
        for version in &versions {
            for file in *files {
                let path = version.dir.join(file);
                let contents = fs::read_to_string(&path).map_err(|_| Error::VerbatimMissing {
                    krate: (*krate).to_owned(),
                    version: version.version.clone(),
                    file: (*file).to_owned(),
                    dir: version.dir.display().to_string(),
                })?;
                let _ = write!(
                    text,
                    "\n{RULE}\n{krate} {}: {file}\n{UNDERLINE}\n{contents}",
                    version.version
                );
                if !contents.ends_with('\n') {
                    text.push('\n');
                }
            }
        }
    }
    Ok(text)
}

/// Appends the [`VERBATIM`] appendix to the notices at `out`, from what
/// `cargo metadata` says of the workspace at `root`.
fn append_verbatim(runner: &mut impl Runner, root: &Path, out: &Path) -> Result<(), Error> {
    let metadata = runner
        .read(&Cmd::new("cargo", &["metadata", "--format-version", "1", "--locked"]).dir(root))?;
    let appendix = appendix(&metadata, VERBATIM)?;
    // The file cargo-about wrote; it is an error for it to be missing.
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(out)
        .map_err(io(out))?;
    file.write_all(appendix.as_bytes()).map_err(io(out))
}

/// The cargo-about release that writes the file. It is pinned because
/// another release can read a crate's license files otherwise, and the file
/// changes only with the crates.
pub const CARGO_ABOUT_VERSION: &str = "0.9.3";

/// cargo-about's configuration, from the repository's root.
pub const CONFIG: &str = "about.toml";

/// The template that renders the file, from the repository's root.
pub const TEMPLATE: &str = "packaging/third-party-notices.hbs";

/// The file's name, in every package.
pub const FILE_NAME: &str = "THIRD-PARTY-NOTICES.txt";

/// Where the builders write it, from the repository's root: beside the
/// release binaries, where each packager takes the files it ships from.
pub const OUT: &str = "target/release/THIRD-PARTY-NOTICES.txt";

/// Installs cargo-about at [`CARGO_ABOUT_VERSION`] unless `cargo about` is
/// that release.
fn install(runner: &mut impl Runner) -> Result<(), Error> {
    // Asked as the generation runs it: through cargo, which finds its binary
    // on `PATH`. It prints `cargo-about <version>`.
    let installed = runner
        .read(&Cmd::new("cargo", &["about", "--version"]))
        .ok()
        .and_then(|version| version.split_whitespace().nth(1).map(str::to_owned));
    if installed.as_deref() == Some(CARGO_ABOUT_VERSION) {
        return Ok(());
    }
    println!("Installing cargo-about {CARGO_ABOUT_VERSION}");
    // The binary is behind the crate's `cli` feature.
    runner.run(&Cmd::new(
        "cargo",
        &[
            "install",
            "--locked",
            "cargo-about",
            "--version",
            CARGO_ABOUT_VERSION,
            "--features",
            "cli",
        ],
    ))?;
    Ok(())
}

/// Where to write the notices: `out`, a path the caller gives from where
/// they are, or [`OUT`] under `root`.
fn out_path(root: &Path, out: Option<&Path>) -> Result<PathBuf, Error> {
    out.map_or_else(
        || Ok(root.join(OUT)),
        |path| std::path::absolute(path).map_err(io(path)),
    )
}

/// Writes the notices for the workspace at `root` to `out`, or to [`OUT`]
/// under `root`, and returns where.
///
/// # Errors
///
/// When cargo-about cannot be installed, a crate cannot be fetched, a crate's
/// license is not accepted or cannot be determined, a [`VERBATIM`] entry no
/// longer matches the graph, or the file cannot be written.
pub fn generate(
    runner: &mut impl Runner,
    root: &Path,
    out: Option<&Path>,
) -> Result<PathBuf, Error> {
    let out = out_path(root, out)?;
    install(runner)?;
    runner.run(&Cmd::new("cargo", &["fetch", "--locked"]).dir(root))?;
    if let Some(dir) = out.parent() {
        fs::create_dir_all(dir).map_err(io(dir))?;
    }
    let out_arg = out.to_string_lossy();
    runner.run(
        &Cmd::new(
            "cargo",
            &[
                "about",
                "generate",
                "--workspace",
                "--offline",
                "--locked",
                "--fail",
                "-c",
                CONFIG,
                TEMPLATE,
                "-o",
                &out_arg,
            ],
        )
        .dir(root),
    )?;
    append_verbatim(runner, root, &out)?;
    println!("Third-party notices written to {}", out.display());
    Ok(out)
}

/// What the builders' tests stand in for cargo-about and the registry with.
#[cfg(test)]
#[cfg(unix)]
pub(crate) mod fake {
    use super::*;

    /// A workspace under `root`, as cargo-about and the registry leave it.
    ///
    /// The notices cargo-about wrote are at [`OUT`], and every [`VERBATIM`]
    /// crate's files under `root/registry`. Returns the `cargo metadata`
    /// output that names them.
    #[must_use]
    pub fn workspace(root: &Path) -> String {
        let out = root.join(OUT);
        fs::create_dir_all(out.parent().unwrap()).unwrap();
        fs::write(&out, "notices\n").unwrap();
        let packages: Vec<Value> = VERBATIM
            .iter()
            .map(|(krate, files)| {
                let dir = root.join("registry").join(format!("{krate}-1.0.0"));
                fs::create_dir_all(&dir).unwrap();
                for file in *files {
                    fs::write(dir.join(file), format!("{krate}'s {file}\n")).unwrap();
                }
                serde_json::json!({
                    "name": krate,
                    "version": "1.0.0",
                    "manifest_path": dir.join("Cargo.toml"),
                })
            })
            .collect();
        serde_json::json!({ "packages": packages }).to_string()
    }
}

// The tools build on every OS; their tests compare Unix paths.
#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::process::{Fake, Script};

    const ABOUT: &str = "cargo-about 0.9.3\n";

    const INSTALL: &str = "cargo install --locked cargo-about --version 0.9.3 --features cli";

    const METADATA: &str = "cargo metadata --format-version 1 --locked";

    fn generation(out: &str) -> String {
        format!(
            "cargo about generate --workspace --offline --locked --fail -c about.toml \
             packaging/third-party-notices.hbs -o {out}"
        )
    }

    /// A machine with cargo-about at `version`, which writes `notices` where
    /// `-o` says, and with the [`fake::workspace`] under `root`.
    fn machine(root: &Path, version: Result<&'static str, ()>) -> Script {
        let metadata = fake::workspace(root);
        Script::default()
            .on("cargo about --version", move || version.map(str::to_owned))
            .on_cmd("cargo about generate", |cmd| {
                fs::write(cmd.args.last().unwrap(), "notices\n").unwrap();
                Ok(String::new())
            })
            .on("cargo metadata", move || Ok(metadata.clone()))
    }

    #[test]
    fn renders_the_template_beside_the_release_binaries_and_appends_the_verbatim_files() {
        let root = tempfile::tempdir().unwrap();
        let metadata = fake::workspace(root.path());
        let mut runner = Fake::answering(&[ABOUT, &metadata]);
        let out = generate(&mut runner, root.path(), None).unwrap();
        assert_eq!(
            out,
            root.path().join("target/release/THIRD-PARTY-NOTICES.txt")
        );
        assert_eq!(
            runner.lines(),
            [
                "cargo about --version".to_owned(),
                "cargo fetch --locked".to_owned(),
                generation(&out.display().to_string()),
                METADATA.to_owned(),
            ]
        );
        for cmd in &runner.ran[1..] {
            assert_eq!(cmd.dir.as_deref(), Some(root.path()), "{cmd}");
        }
        let text = fs::read_to_string(&out).unwrap();
        assert!(
            text.starts_with(&format!(
                "notices\n\n{RULE}\nLICENSE FILES REPRODUCED VERBATIM\n"
            )),
            "{text}"
        );
        for (krate, files) in VERBATIM {
            for file in *files {
                let section = format!("{krate} 1.0.0: {file}\n{UNDERLINE}\n{krate}'s {file}\n");
                assert!(text.contains(&section), "{section}\n{text}");
            }
        }
    }

    #[test]
    fn writes_where_it_is_told_from_the_callers_directory() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("elsewhere/notices.txt");
        let mut runner = machine(root.path(), Ok(ABOUT));
        assert_eq!(generate(&mut runner, root.path(), Some(&out)).unwrap(), out);
        assert_eq!(runner.lines[2], generation(&out.display().to_string()));
        let text = fs::read_to_string(&out).unwrap();
        assert!(text.starts_with("notices\n\n"), "{text}");
        assert!(text.contains("LICENSE FILES REPRODUCED VERBATIM"), "{text}");

        assert_eq!(
            out_path(root.path(), Some(Path::new("n.txt"))).unwrap(),
            std::env::current_dir().unwrap().join("n.txt")
        );
        assert_eq!(out_path(root.path(), None).unwrap(), root.path().join(OUT));
    }

    #[test]
    fn installs_the_pinned_release_when_cargo_about_is_missing_or_another() {
        for answer in [Err(()), Ok("cargo-about 0.9.2\n"), Ok("")] {
            let root = tempfile::tempdir().unwrap();
            let mut runner = machine(root.path(), answer);
            generate(&mut runner, root.path(), None).unwrap();
            assert_eq!(
                runner.lines[..3],
                ["cargo about --version", INSTALL, "cargo fetch --locked"],
                "{answer:?}"
            );
        }
    }

    #[test]
    fn a_failed_install_fetch_generation_or_metadata_fails_the_run_there() {
        for (step, line) in [
            (1, INSTALL),
            (2, "cargo fetch --locked"),
            (3, "cargo about generate"),
            (4, METADATA),
        ] {
            let root = tempfile::tempdir().unwrap();
            // Nothing answers the version, so the install runs: step 1.
            let mut runner = Fake {
                fail_at: Some(step),
                ..Fake::default()
            };
            let error = generate(&mut runner, root.path(), None).unwrap_err();
            assert!(
                error.to_string().starts_with(&format!("`{line}")),
                "{error}"
            );
            assert_eq!(runner.ran.len(), step + 1, "{:?}", runner.lines());
        }
    }

    /// The fixture's registry: alpha at 0.9.1 and 1.2.0, each with a
    /// `LICENSE` and a `NOTICE` that ends without a newline; and the fixture
    /// `cargo metadata` output that names them, and beta, which no entry
    /// lists.
    fn registry() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        for version in ["0.9.1", "1.2.0"] {
            let crate_dir = dir.path().join(format!("alpha-{version}"));
            fs::create_dir_all(&crate_dir).unwrap();
            fs::write(
                crate_dir.join("LICENSE"),
                format!("alpha {version}'s license\n"),
            )
            .unwrap();
            fs::write(
                crate_dir.join("NOTICE"),
                format!("Copyright alpha {version}"),
            )
            .unwrap();
        }
        let metadata = include_str!("../testdata/cargo-metadata.json")
            .replace("@REGISTRY@", &dir.path().display().to_string());
        (dir, metadata)
    }

    #[test]
    fn appends_every_file_of_every_version_of_a_listed_crate_as_it_ships() {
        let (_registry, metadata) = registry();
        let text = appendix(&metadata, &[("alpha", &["LICENSE", "NOTICE"])]).unwrap();
        let sections: Vec<&str> = text.split(&format!("\n{RULE}\n")).collect();
        assert_eq!(sections[..2], ["", "LICENSE FILES REPRODUCED VERBATIM"]);
        let section = |version: &str, file: &str, contents: &str| {
            format!("alpha {version}: {file}\n{UNDERLINE}\n{contents}\n")
        };
        assert_eq!(
            sections[3..],
            [
                section("0.9.1", "LICENSE", "alpha 0.9.1's license"),
                section("0.9.1", "NOTICE", "Copyright alpha 0.9.1"),
                section("1.2.0", "LICENSE", "alpha 1.2.0's license"),
                section("1.2.0", "NOTICE", "Copyright alpha 1.2.0"),
            ]
        );
        assert!(!text.contains("beta"), "{text}");
    }

    #[test]
    fn a_listed_crate_no_longer_in_the_graph_fails_naming_the_list() {
        let (_registry, metadata) = registry();
        let error = appendix(
            &metadata,
            &[("alpha", &["LICENSE"]), ("gone", &["LICENSE"])],
        )
        .unwrap_err();
        assert!(
            matches!(&error, Error::VerbatimGone { krate } if krate == "gone"),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            "gone is in third_party_notices::VERBATIM but no longer in the dependency graph: \
             take its entry out of tools/rusty-photon-ci/src/third_party_notices.rs"
        );
    }

    #[test]
    fn a_version_without_a_listed_file_fails_naming_it() {
        let (registry, metadata) = registry();
        fs::remove_file(registry.path().join("alpha-0.9.1/NOTICE")).unwrap();
        let error = appendix(&metadata, &[("alpha", &["LICENSE", "NOTICE"])]).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "alpha 0.9.1 has no NOTICE ({}/alpha-0.9.1): make its third_party_notices::VERBATIM \
                 entry in tools/rusty-photon-ci/src/third_party_notices.rs name the license files \
                 that version ships",
                registry.path().display()
            )
        );
    }

    #[test]
    fn refuses_what_is_not_cargo_metadatas_output() {
        for output in ["", "{}", r#"{"packages": [{"name": "alpha"}]}"#] {
            let error = appendix(output, &[("alpha", &["LICENSE"])]).unwrap_err();
            assert!(matches!(error, Error::Metadata { .. }), "{output}: {error}");
        }
    }

    /// The pinned paths are the repository's own files.
    #[test]
    fn the_configuration_and_the_template_are_where_the_run_looks() {
        let root = crate::repo_root();
        for file in [CONFIG, TEMPLATE] {
            assert!(root.join(file).is_file(), "{file}");
        }
        assert!(OUT.ends_with(FILE_NAME));
    }
}
