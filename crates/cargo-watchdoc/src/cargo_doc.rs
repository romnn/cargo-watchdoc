//! Runs `cargo doc` and finds the docs it wrote.

use cargo_metadata::{Message, Metadata, MetadataCommand, Package, camino::Utf8PathBuf};
use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

/// The docs of a successful build.
#[derive(Clone, Debug)]
pub struct Docs {
    /// Holds one directory per documented crate.
    pub directory: Utf8PathBuf,
    /// The crate whose docs open first.
    pub landing_crate: String,
    /// Differs between any two builds, also across restarts, so a page can tell that it is outdated.
    pub revision: String,
}

/// The docs of one crate, as cargo reports them.
struct CrateDocs {
    manifest_path: Utf8PathBuf,
    /// The path `<docs>/<crate>/index.html`.
    index: Utf8PathBuf,
}

/// Returns the values `args` give to `option`, as in `--package foo`, `--package=foo` or `-pfoo`.
fn option_values<'a>(args: &'a [String], option: &str) -> Vec<&'a str> {
    let mut args = args.iter().map(String::as_str);
    let mut values = Vec::new();
    while let Some(arg) = args.next() {
        if arg == option {
            values.extend(args.next());
        } else if let Some(value) = arg.strip_prefix(option) {
            values.push(value.strip_prefix('=').unwrap_or(value));
        }
    }
    values
}

/// Describes the project that `cargo doc` documents when it is given `args`.
pub fn metadata(args: &[String]) -> eyre::Result<Metadata> {
    let mut options = Vec::new();
    for option in ["--manifest-path", "--config"] {
        for value in option_values(args, option) {
            options.push(format!("{option}={value}"));
        }
    }
    for flag in ["--locked", "--offline", "--frozen"] {
        if args.iter().any(|arg| arg == flag) {
            options.push(flag.to_string());
        }
    }

    let mut command = MetadataCommand::new();
    command.other_options(options);
    // `cargo metadata` has no `--target-dir`.
    if let Some(directory) = option_values(args, "--target-dir").last() {
        command.env("CARGO_TARGET_DIR", directory);
    }
    Ok(command.exec()?)
}

/// Runs `cargo doc` with `args` and returns the docs it wrote, or `None` if there are none.
///
/// `open` is the package whose docs open first.
pub async fn build(
    args: &[String],
    metadata: &Metadata,
    open: Option<&str>,
) -> eyre::Result<Option<Docs>> {
    let output = tokio::process::Command::new("cargo")
        .arg("doc")
        // Reports the written files on stdout, and still prints progress and warnings on stderr.
        .arg("--message-format=json-render-diagnostics")
        .args(args)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .wrap_err("failed to run cargo doc")?
        .wait_with_output()
        .await?;
    if !output.status.success() {
        return Ok(None);
    }

    let mut crates = Vec::new();
    for message in Message::parse_stream(output.stdout.as_slice()) {
        let Message::CompilerArtifact(artifact) = message? else {
            continue;
        };
        for file in artifact.filenames {
            if file.file_name() == Some("index.html") {
                crates.push(CrateDocs {
                    manifest_path: artifact.manifest_path.clone(),
                    index: file,
                });
            }
        }
    }

    let Some(landing) = landing_crate(&crates, args, metadata, open) else {
        eprintln!("warning: cargo doc wrote no docs");
        return Ok(None);
    };
    let mut parents = landing.index.ancestors().skip(1);
    let crate_directory = parents.next().ok_or_eyre("docs outside a directory")?;
    let directory = parents.next().ok_or_eyre("docs outside a directory")?;
    Ok(Some(Docs {
        directory: directory.to_path_buf(),
        landing_crate: crate_directory
            .file_name()
            .ok_or_eyre("docs of a crate without a name")?
            .to_string(),
        revision: SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_nanos()
            .to_string(),
    }))
}

/// Picks the crate whose docs open first.
fn landing_crate<'a>(
    crates: &'a [CrateDocs],
    args: &[String],
    metadata: &Metadata,
    open: Option<&str>,
) -> Option<&'a CrateDocs> {
    let selected = ["--package", "-p"]
        .into_iter()
        .find_map(|option| option_values(args, option).first().copied());
    let candidates: Vec<&Package> = match open.or(selected) {
        Some(name) => metadata
            .packages
            .iter()
            .filter(|package| package.name == name)
            .collect(),
        None => metadata
            .root_package()
            .into_iter()
            .chain(metadata.workspace_default_packages())
            .collect(),
    };
    // Cargo documents a library before the binaries of its package.
    let landing = candidates.iter().find_map(|package| {
        crates
            .iter()
            .find(|docs| docs.manifest_path == package.manifest_path)
    });
    if landing.is_none()
        && let Some(name) = open
    {
        eprintln!("warning: cargo doc wrote no docs for `{name}`");
    }
    // Cargo documents dependencies first, so the last crate is one it was asked for.
    landing.or(crates.last())
}

#[cfg(test)]
mod tests {
    use super::option_values;
    use googletest::prelude::*;

    #[test]
    fn option_values_reads_every_spelling() {
        let args = ["--no-deps", "-p", "one", "-ptwo", "--package=three", "-p"].map(str::to_string);
        assert_that!(
            option_values(&args, "-p"),
            elements_are![eq(&"one"), eq(&"two")]
        );
        assert_that!(
            option_values(&args, "--package"),
            elements_are![eq(&"three")]
        );
    }
}
