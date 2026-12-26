//! Runs `cargo doc` and finds the docs it wrote.

use crate::watch::WATCHES_TREES;
use cargo_metadata::{Message, Metadata, MetadataCommand, Package, camino::Utf8PathBuf};
use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;
use walkdir::WalkDir;

/// The docs of a successful build.
#[derive(Clone, Debug)]
pub struct Docs {
    /// Holds one directory per documented crate.
    ///
    /// This is a copy, because cargo deletes the docs of a crate before it builds them again.
    pub directory: Arc<TempDir>,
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
pub fn metadata(args: &[String]) -> eyre::Result<Metadata> {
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
    let output = tokio::process::Command::new("cargo")
        .args(["doc", "--message-format", message_format])
        // Cargo reads its configuration again for every build, while the watcher ignores this one.
        // As a variable, it would also reach a cargo that a build script runs.
        .args(["--target-dir", metadata.target_directory.as_str()])
        .args(forwarded)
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
        let artifact = match message? {
            Message::CompilerArtifact(artifact) => artifact,
            // Such as the output of `--help`.
            Message::TextLine(line) => {
                println!("{line}");
                continue;
            }
            _ => continue,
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
    let crate_directory = landing.index.parent().ok_or_eyre("no crate directory")?;
    let directory = crate_directory.parent().ok_or_eyre("no docs directory")?;
    let copy = tokio::task::spawn_blocking({
        let directory = directory.to_path_buf();
        let target_directory = metadata.target_directory.clone();
        move || copy(directory.as_std_path(), target_directory.as_std_path())
    });
    Ok(Some(Docs {
        directory: Arc::new(copy.await?.wrap_err("failed to copy the docs")?),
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

/// Copies `docs` into a temporary directory that no watch covers.
///
/// A copy of many files inside a watched directory makes the system drop events, which starts the
/// next build and so the next copy.
/// The target directory is the better place elsewhere, since the system may keep its temporary
/// files in memory.
fn copy(docs: &Path, target_directory: &Path) -> eyre::Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("watchdoc-");
    let copy = if WATCHES_TREES {
        builder.tempdir()?
    } else {
        builder.tempdir_in(target_directory)?
    };
    for entry in WalkDir::new(docs).min_depth(1) {
        let entry = entry?;
        let to = copy.path().join(entry.path().strip_prefix(docs)?);
        if entry.file_type().is_dir() {
            std::fs::create_dir(to)?;
        } else {
            std::fs::copy(entry.path(), to)?;
        }
    }
    Ok(copy)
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
