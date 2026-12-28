//! Runs `cargo doc` and finds the docs it wrote.

use axum::body::Bytes;
use cargo_metadata::{
    Message, Metadata, MetadataCommand, Package,
    camino::{Utf8Path, Utf8PathBuf},
};
use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use walkdir::WalkDir;

/// The docs of a successful build.
#[derive(Debug)]
pub struct Docs {
    /// Cargo writes the docs here, with one directory per crate.
    pub directory: Utf8PathBuf,
    /// The files of the workspace and its path dependencies, by their path.
    ///
    /// Cargo deletes the docs of a crate before it builds them again, and an edit only changes these.
    pub pages: HashMap<PathBuf, Bytes>,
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

/// What `args` say about one option.
struct Split<'a> {
    values: Vec<&'a str>,
    /// The arguments that are not about the option.
    others: Vec<&'a str>,
}

/// Looks up an option by its `names`, as in `--package foo`, `--package=foo`, `-p foo` or `-pfoo`.
fn split_option<'a>(args: &'a [impl AsRef<str>], names: &[&str]) -> Split<'a> {
    let mut split = Split {
        values: Vec::new(),
        others: Vec::new(),
    };
    let mut args = args.iter().map(AsRef::as_ref);
    while let Some(arg) = args.next() {
        if names.contains(&arg) {
            split.values.extend(args.next());
            continue;
        }
        let attached = names.iter().find_map(|name| {
            let value = arg.strip_prefix(name)?;
            match value.strip_prefix('=') {
                Some(value) => Some(value),
                // Only the value of a short option may follow without a `=`.
                None => (!name.starts_with("--")).then_some(value),
            }
        });
        match attached {
            Some(value) => split.values.push(value),
            None => split.others.push(arg),
        }
    }
    split
}

/// Describes the project that `cargo doc` documents when it is given `args`.
pub async fn metadata(args: &[String]) -> eyre::Result<Metadata> {
    let mut options = Vec::new();
    for value in split_option(args, &["--manifest-path", "-m"]).values {
        options.push(format!("--manifest-path={value}"));
    }
    for value in split_option(args, &["--config"]).values {
        options.push(format!("--config={value}"));
    }
    for value in split_option(args, &["--features", "-F"]).values {
        options.push(format!("--features={value}"));
    }
    for flag in [
        "--all-features",
        "--no-default-features",
        "--locked",
        "--offline",
        "--frozen",
    ] {
        if args.iter().any(|arg| arg == flag) {
            options.push(flag.to_string());
        }
    }

    let mut command = MetadataCommand::new();
    command.other_options(options);
    // `cargo metadata` has no `--target-dir`.
    if let Some(directory) = split_option(args, &["--target-dir"]).values.last() {
        command.env("CARGO_TARGET_DIR", directory);
    }
    Ok(tokio::task::spawn_blocking(move || command.exec()).await??)
}

/// Runs `cargo doc` with `args` and returns the docs it wrote, or `None` if there are none.
///
/// `open` is the package whose docs open first.
pub async fn build(
    args: &[String],
    metadata: &Metadata,
    open: Option<&str>,
) -> eyre::Result<Option<Docs>> {
    // With this format, cargo reports the written files on stdout, and still prints progress and
    // warnings on stderr.
    // It allows no other format beside it, so the ones for people are translated, and cargo itself
    // rejects the rest.
    let args_beside_target = split_option(args, &["--target-dir"]).others;
    let format = split_option(&args_beside_target, &["--message-format"]);
    let (message_format, forwarded) = match format.values.as_slice() {
        ["short"] => (
            "json-render-diagnostics,json-diagnostic-short",
            format.others,
        ),
        ["human"] => ("json-render-diagnostics", format.others),
        _ => ("json-render-diagnostics", args_beside_target.clone()),
    };
    let mut cargo = tokio::process::Command::new("cargo")
        .args(["doc", "--message-format", message_format])
        // Cargo reads its configuration again for every build, while the watcher ignores this one.
        // As a variable, it would also reach a cargo that a build script runs.
        .args(["--target-dir", metadata.target_directory.as_str()])
        .args(forwarded)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .wrap_err("failed to run cargo doc")?;
    let stdout = cargo.stdout.take().ok_or_eyre("stdout is piped")?;
    let mut lines = BufReader::new(stdout).lines();

    let mut crates = Vec::new();
    let mut pages = HashMap::new();
    while let Some(line) = lines.next_line().await? {
        let artifact = match serde_json::from_str(&line) {
            Ok(Message::CompilerArtifact(artifact)) => artifact,
            Ok(_) => continue,
            // Such as the output of `--help`.
            Err(_) => {
                println!("{line}");
                continue;
            }
        };
        let is_local = metadata.packages.iter().any(|package| {
            package.manifest_path == artifact.manifest_path && package.source.is_none()
        });
        for file in artifact.filenames {
            if file.file_name() != Some("index.html") {
                continue;
            }
            if is_local && let Some(directory) = file.parent() {
                let directory = directory.to_path_buf();
                pages.extend(tokio::task::spawn_blocking(move || read_pages(&directory)).await?);
            }
            crates.push(CrateDocs {
                manifest_path: artifact.manifest_path.clone(),
                index: file,
            });
        }
    }
    if !cargo.wait().await?.success() {
        return Ok(None);
    }

    let Some(landing) = landing_crate(&crates, args, metadata, open) else {
        eprintln!("warning: cargo doc wrote no docs");
        return Ok(None);
    };
    let crate_directory = landing.index.parent().ok_or_eyre("no crate directory")?;
    let directory = crate_directory.parent().ok_or_eyre("no docs directory")?;
    Ok(Some(Docs {
        directory: directory.to_path_buf(),
        pages,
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

/// Returns the files in the docs of a crate, by their path.
///
/// This has to happen as soon as cargo reports the crate, because another `cargo doc` can delete
/// them once this one ends.
/// The server looks in the directory for a file that is already gone.
fn read_pages(directory: &Utf8Path) -> HashMap<PathBuf, Bytes> {
    WalkDir::new(directory)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|file| {
            let content = std::fs::read(file.path()).ok()?;
            Some((file.into_path(), content.into()))
        })
        .collect()
}

/// Picks the crate whose docs open first.
fn landing_crate<'a>(
    crates: &'a [CrateDocs],
    args: &[String],
    metadata: &Metadata,
    open: Option<&str>,
) -> Option<&'a CrateDocs> {
    let selected = split_option(args, &["--package", "-p"])
        .values
        .first()
        .copied();
    let mut candidates: Vec<&Package> = Vec::new();
    if let Some(name) = open.or(selected) {
        candidates.extend(
            metadata
                .packages
                .iter()
                .filter(|package| package.name == name),
        );
    } else {
        candidates.extend(metadata.root_package());
        // Cargo reports these since 1.71.
        if metadata.workspace_default_members.is_available() {
            candidates.extend(metadata.workspace_default_packages());
        }
    }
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
    use super::split_option;
    use googletest::prelude::*;

    #[test]
    fn split_option_reads_the_spellings_cargo_accepts() {
        let args = [
            "-p",
            "one",
            "-ptwo",
            "--package",
            "three",
            "--package=four",
            // Not an option of cargo.
            "--packagefive",
            "--no-deps",
            // A missing value.
            "-p",
        ]
        .map(str::to_string);
        let split = split_option(&args, &["--package", "-p"]);
        assert_that!(
            split.values,
            elements_are![eq(&"one"), eq(&"two"), eq(&"three"), eq(&"four")]
        );
        assert_that!(
            split.others,
            elements_are![eq(&"--packagefive"), eq(&"--no-deps")]
        );
    }
}
