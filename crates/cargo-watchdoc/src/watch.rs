//! Watches the files the docs can depend on.

use cargo_metadata::{Metadata, camino::Utf8Path};
use color_eyre::eyre;
use ignore_files::IgnoreFile;
use normalize_path::NormalizePath as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Notify;
use watchexec::{Config, Watchexec, error::RuntimeError, filter::Filterer};
use watchexec_events::{Event, Priority};
use watchexec_filterer_globset::GlobsetFilterer;

/// Files that editors and tools write anywhere in a project.
const IGNORED_FILES: &[&str] = &[
    // Mac
    "**/.DS_Store",
    // Vim
    "**/*.sw?",
    "**/*.sw?x",
    // Emacs
    "**/#*#",
    "**/.#*",
    // Kate
    "**/.*.kate-swp",
    // SQLite
    "**/*.db",
    "**/*.db-*",
    // Rust
    "**/rustc-ice-*.txt",
];

/// Directories that version control keeps anywhere in a project.
const IGNORED_DIRECTORIES: &[&str] = &["**/.git", "**/.hg", "**/.svn"];

/// A directory that is watched, with everything below it.
#[derive(Debug)]
struct Directory {
    /// The real path, because macOS reports the files below a symbolic link by theirs.
    root: PathBuf,
    /// Passes the events of files the docs can depend on.
    filter: GlobsetFilterer,
}

/// Filters an event by the rules of the first directory that contains it.
#[derive(Debug)]
struct PerDirectory(Vec<Directory>);

impl Filterer for PerDirectory {
    fn check_event(&self, event: &Event, priority: Priority) -> Result<bool, RuntimeError> {
        let directory = self.0.iter().find(|directory| {
            event
                .paths()
                .any(|(path, _)| path.starts_with(&directory.root))
        });
        match directory {
            Some(directory) => directory.filter.check_event(event, priority),
            // Not about a file, such as a signal.
            None => Ok(true),
        }
    }
}

/// Returns the watcher that notifies `changed` of every change and quits on a signal.
pub async fn watcher(metadata: &Metadata, changed: Arc<Notify>) -> eyre::Result<Watchexec> {
    let mut config = Config::default();
    // Events are filtered only after they are queued, and a build writes many files at once.
    // Without a limit, those cannot crowd out an edit.
    config.event_channel_size = usize::MAX;
    // Returns at once, because events and signals queue up until it does.
    config.on_action(move |mut action| {
        if action.signals().next().is_some() {
            action.quit();
        } else if action.paths().next().is_some() {
            changed.notify_one();
        }
        action
    });
    config.on_error(|hook| {
        eprintln!(
            "warning: changes may be missed: {:#}",
            eyre::Report::new(hook.error)
        );
    });
    let directories = directories(metadata).await?;
    config.pathset(directories.iter().map(|directory| directory.root.clone()));
    config.filterer(PerDirectory(directories));
    Ok(Watchexec::with_config(config)?)
}

/// Returns the workspace, followed by the path dependencies outside it.
async fn directories(metadata: &Metadata) -> eyre::Result<Vec<Directory>> {
    let mut packages: Vec<&Utf8Path> = metadata
        .packages
        .iter()
        // Only a package from a registry or a git repository has a source.
        .filter(|package| package.source.is_none())
        .filter_map(|package| package.manifest_path.parent())
        .collect();
    // Puts a directory before those inside it, which it covers.
    packages.sort_unstable();

    let (user_ignores, _) = ignore_files::from_environment(None).await;
    let mut directories: Vec<Directory> = Vec::new();
    // The workspace is first because it can lie in a dependency that ignores it, such as a
    // playground.
    for path in std::iter::once(metadata.workspace_root.as_path()).chain(packages) {
        let root = dunce::canonicalize(path)?;
        if !directories
            .iter()
            .any(|directory| root.starts_with(&directory.root))
        {
            let filter = filter(metadata, path, &root, &user_ignores).await?;
            directories.push(Directory { root, filter });
        }
    }
    Ok(directories)
}

/// Returns the filter of the directory that cargo knows as `path`, and whose real path is `root`.
async fn filter(
    metadata: &Metadata,
    path: &Utf8Path,
    root: &Path,
    user_ignores: &[IgnoreFile],
) -> eyre::Result<GlobsetFilterer> {
    // `cargo doc` writes to these, so watching them would let each build start the next one.
    let build_output = [
        Some(metadata.target_directory.as_path()),
        metadata.build_directory.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter_map(|directory| anchored_glob(path, directory));

    let ignored_directories = IGNORED_DIRECTORIES
        .iter()
        .map(ToString::to_string)
        .chain(build_output)
        // A glob matches one path, not what lies below it.
        .flat_map(|glob| [format!("{glob}/**"), glob]);
    let ignores = IGNORED_FILES
        .iter()
        .map(ToString::to_string)
        .chain(ignored_directories)
        .map(|glob| (glob, None));

    let (mut ignore_files, _) = ignore_files::from_origin(root).await;
    ignore_files.extend_from_slice(user_ignores);

    Ok(GlobsetFilterer::new(root, [], ignores, [], ignore_files, []).await?)
}

/// Returns the gitignore glob for exactly `directory`, or `None` if it lies outside `root`.
fn anchored_glob(root: &Utf8Path, directory: &Utf8Path) -> Option<String> {
    // Cargo keeps the `..` of a configured directory.
    let directory = directory.as_std_path().normalize();
    let relative = directory.strip_prefix(root).ok()?;
    let mut glob = String::new();
    for component in relative.components() {
        glob.push('/');
        // The name is literal, but a glob gives these characters a meaning.
        for character in component.as_os_str().to_string_lossy().chars() {
            if matches!(character, '*' | '?' | '[' | ']' | '{' | '}' | '\\') {
                glob.push('\\');
            }
            glob.push(character);
        }
    }
    Some(glob)
}

#[cfg(test)]
mod tests {
    use cargo_metadata::MetadataCommand;
    use color_eyre::eyre;
    use googletest::prelude::*;
    use indoc::{formatdoc, indoc};
    use normalize_path::NormalizePath as _;
    use std::collections::HashMap;
    use std::path::Path;
    use tempfile::TempDir;
    use watchexec::filter::Filterer as _;
    use watchexec_events::{Event, Priority, Tag};

    /// Creates a package without a `.gitignore`.
    fn write_package(directory: &Path, name: &str, dependencies: &str) -> eyre::Result<()> {
        std::fs::create_dir_all(directory.join("src"))?;
        std::fs::write(directory.join("src/lib.rs"), "")?;
        let manifest = formatdoc! {r#"
            [package]
            name = "{name}"
            edition = "2024"

            [dependencies]
            {dependencies}
        "#};
        std::fs::write(directory.join("Cargo.toml"), manifest)?;
        Ok(())
    }

    /// Creates the packages `app` and `shared` beside each other, of which `app` depends on
    /// `shared`.
    fn app_and_shared() -> eyre::Result<TempDir> {
        let parent = tempfile::tempdir()?;
        write_package(
            &parent.path().join("app"),
            "app",
            r#"shared = { path = "../shared" }"#,
        )?;
        write_package(&parent.path().join("shared"), "shared", "")?;
        Ok(parent)
    }

    /// Returns those of `paths` whose events start a build of `workspace`.
    ///
    /// The paths and `target_directory` are relative to the workspace.
    async fn watched<'a>(
        workspace: &Path,
        target_directory: &str,
        paths: &[&'a str],
    ) -> eyre::Result<Vec<&'a str>> {
        let metadata = MetadataCommand::new()
            .current_dir(workspace)
            .env("CARGO_TARGET_DIR", target_directory)
            .exec()?;
        let filterer = super::PerDirectory(super::directories(&metadata).await?);
        let workspace = dunce::canonicalize(workspace)?;

        let mut watched = Vec::new();
        for path in paths {
            let event = Event {
                tags: vec![Tag::Path {
                    path: workspace.join(path).normalize(),
                    file_type: None,
                }],
                metadata: HashMap::new(),
            };
            if filterer.check_event(&event, Priority::Normal)? {
                watched.push(*path);
            }
        }
        Ok(watched)
    }

    /// A build that sees its own output as a change would start the next build forever.
    #[tokio::test]
    async fn build_output_starts_no_build() -> eyre::Result<()> {
        let workspace = tempfile::tempdir()?;
        write_package(workspace.path(), "demo", "")?;
        let paths = ["target", "target/doc/demo/index.html", "src/lib.rs"];
        assert_that!(
            watched(workspace.path(), "target", &paths).await?,
            elements_are![eq(&"src/lib.rs")]
        );
        Ok(())
    }

    #[tokio::test]
    async fn build_output_in_a_path_dependency_starts_no_build() -> eyre::Result<()> {
        let parent = app_and_shared()?;
        let paths = ["../shared/out/doc/crates.js", "../shared/src/lib.rs"];
        assert_that!(
            watched(&parent.path().join("app"), "../shared/out", &paths).await?,
            elements_are![eq(&"../shared/src/lib.rs")]
        );
        Ok(())
    }

    /// The file that `core.excludesFile` names can lie anywhere, so its rules apply where it is
    /// configured.
    #[tokio::test]
    async fn ignore_rules_apply_to_their_own_project() -> eyre::Result<()> {
        let parent = app_and_shared()?;
        let shared = parent.path().join("shared");
        let excludes = shared.join("excludes");
        std::fs::write(
            &excludes,
            indoc! {"
                /target
                local.rs
            "},
        )?;
        std::fs::create_dir(shared.join(".git"))?;
        std::fs::write(
            shared.join(".git/config"),
            formatdoc! {"
                [core]
                excludesFile = {}
                ",
                // A backslash would start an escape sequence.
                excludes.display().to_string().replace('\\', "/")
            },
        )?;

        let paths = [
            "../shared/target/doc/crates.js",
            "../shared/src/local.rs",
            "src/local.rs",
        ];
        assert_that!(
            watched(&parent.path().join("app"), "target", &paths).await?,
            elements_are![eq(&"src/local.rs")]
        );
        Ok(())
    }

    /// Such as a playground that a library keeps out of its repository.
    #[tokio::test]
    async fn a_dependency_can_contain_and_ignore_the_workspace() -> eyre::Result<()> {
        let shared = tempfile::tempdir()?;
        let workspace = shared.path().join("app");
        write_package(shared.path(), "shared", "")?;
        write_package(&workspace, "app", r#"shared = { path = ".." }"#)?;
        std::fs::write(shared.path().join(".gitignore"), "/app")?;

        let paths = ["src/lib.rs", "target/doc/crates.js", "../src/lib.rs"];
        assert_that!(
            watched(&workspace, "target", &paths).await?,
            elements_are![eq(&"src/lib.rs"), eq(&"../src/lib.rs")]
        );
        Ok(())
    }

    #[tokio::test]
    async fn only_the_configured_target_directory_is_build_output() -> eyre::Result<()> {
        let workspace = tempfile::tempdir()?;
        write_package(workspace.path(), "demo", "")?;
        let paths = [
            "out/[docs]/doc/crates.js",
            "src/target/mod.rs",
            "target/notes.md",
        ];
        assert_that!(
            watched(workspace.path(), "out/[docs]", &paths).await?,
            elements_are![eq(&"src/target/mod.rs"), eq(&"target/notes.md")]
        );
        Ok(())
    }

    #[tokio::test]
    async fn version_control_and_editor_files_start_no_build() -> eyre::Result<()> {
        let workspace = tempfile::tempdir()?;
        write_package(workspace.path(), "demo", "")?;
        let paths = [
            ".git",
            ".git/index",
            "vendored/.git/HEAD",
            "src/.lib.rs.swp",
            ".DS_Store",
            "cache.db",
            "fixtures/example.db/schema.sql",
        ];
        assert_that!(
            watched(workspace.path(), "target", &paths).await?,
            elements_are![eq(&"fixtures/example.db/schema.sql")]
        );
        Ok(())
    }
}
