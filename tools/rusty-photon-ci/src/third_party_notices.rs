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

use std::fs;
use std::path::{Path, PathBuf};

use crate::packaging::{io, Error};
use crate::process::{Cmd, Runner};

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

/// Writes the notices for the workspace at `root` to `out`, or to [`OUT`]
/// under `root`, and returns where.
///
/// # Errors
///
/// When cargo-about cannot be installed, a crate cannot be fetched, a crate's
/// license is not accepted or cannot be determined, or the file cannot be
/// written.
pub fn generate(
    runner: &mut impl Runner,
    root: &Path,
    out: Option<&Path>,
) -> Result<PathBuf, Error> {
    // A path given on the command line is the caller's, from where they are.
    let out = match out {
        Some(path) => std::path::absolute(path).map_err(io(path))?,
        None => root.join(OUT),
    };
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
    println!("Third-party notices written to {}", out.display());
    Ok(out)
}

// The tools build on every OS; their tests compare Unix paths.
#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::process::{Fake, Script};

    const INSTALL: &str = "cargo install --locked cargo-about --version 0.9.3 --features cli";

    fn generation(out: &str) -> String {
        format!(
            "cargo about generate --workspace --offline --locked --fail -c about.toml \
             packaging/third-party-notices.hbs -o {out}"
        )
    }

    #[test]
    fn fetches_every_crate_then_renders_the_template_beside_the_release_binaries() {
        let root = tempfile::tempdir().unwrap();
        let mut runner = Fake::answering(&["cargo-about 0.9.3\n"]);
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
            ]
        );
        for cmd in &runner.ran[1..] {
            assert_eq!(cmd.dir.as_deref(), Some(root.path()), "{cmd}");
        }
        assert!(
            out.parent().unwrap().is_dir(),
            "cargo-about writes no directory"
        );
    }

    #[test]
    fn writes_where_it_is_told_from_the_callers_directory() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("elsewhere/notices.txt");
        let mut runner = Fake::answering(&["cargo-about 0.9.3\n"]);
        assert_eq!(generate(&mut runner, root.path(), Some(&out)).unwrap(), out);
        assert_eq!(
            runner.lines().last().unwrap(),
            &generation(&out.display().to_string())
        );
        assert!(root.path().join("elsewhere").is_dir());

        let mut runner = Fake::answering(&["cargo-about 0.9.3\n"]);
        let relative = generate(&mut runner, root.path(), Some(Path::new("n.txt"))).unwrap();
        assert_eq!(relative, std::env::current_dir().unwrap().join("n.txt"));
    }

    #[test]
    fn installs_the_pinned_release_when_cargo_about_is_missing_or_another() {
        for answer in [Err(()), Ok("cargo-about 0.9.2\n"), Ok("")] {
            let root = tempfile::tempdir().unwrap();
            let mut runner =
                Script::default().on("cargo about --version", move || answer.map(str::to_owned));
            generate(&mut runner, root.path(), None).unwrap();
            assert_eq!(
                runner.lines[..3],
                ["cargo about --version", INSTALL, "cargo fetch --locked"],
                "{answer:?}"
            );
        }
    }

    #[test]
    fn a_failed_install_fetch_or_generation_fails_the_run_there() {
        for (step, line) in [
            (1, INSTALL),
            (2, "cargo fetch --locked"),
            (3, "cargo about generate"),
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
