//! Watches the files the docs can depend on.

use cargo_metadata::Metadata;
use color_eyre::eyre;
use ignore_files::IgnoreFile;
use normalize_path::NormalizePath as _;
use std::collections::{BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Notify;
use watchexec::{Config, Watchexec, error::RuntimeError, filter::Filterer};
use watchexec_events::{Event, FileType, Priority, Tag};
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

/// A watched directory and the ignore rules for the files in it.
#[derive(Debug)]
struct Directory {
    /// The real path, because macOS reports the files below a symbolic link by theirs.
    root: PathBuf,
    filter: GlobsetFilterer,
}

/// The files the docs can depend on.
#[derive(Debug)]
struct Sources {
    /// A directory comes before those inside it.
    directories: Vec<Directory>,
    /// `cargo doc` writes here, so watching it would let each build start the next one.
    build_output: Vec<PathBuf>,
}

impl Sources {
    fn contain(&self, path: &Path, file_type: Option<FileType>) -> Result<bool, RuntimeError> {
        if self
            .build_output
            .iter()
            .any(|output| path.starts_with(output))
        {
            return Ok(false);
        }
        // The innermost directory has the rules for the file.
        let Some(directory) = self
            .directories
            .iter()
            .rfind(|directory| path.starts_with(&directory.root))
        else {
            return Ok(false);
        };
        let event = Event {
            tags: vec![Tag::Path {
                path: path.to_path_buf(),
                file_type,
            }],
            metadata: HashMap::new(),
        };
        directory.filter.check_event(&event, Priority::Normal)
    }
}

impl Filterer for Sources {
    fn check_event(&self, event: &Event, _priority: Priority) -> Result<bool, RuntimeError> {
        for (path, file_type) in event.paths() {
            if self.contain(path, file_type.copied())? {
                return Ok(true);
            }
        }
        // An event without a path is not about a file, such as a signal.
        Ok(event.paths().next().is_none())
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
    let sources = sources(metadata).await?;
    config.pathset(
        sources
            .directories
            .iter()
            .map(|directory| directory.root.clone()),
    );
    config.filterer(sources);
    Ok(Watchexec::with_config(config)?)
}

/// Finds the sources of the workspace and of all path dependencies.
async fn sources(metadata: &Metadata) -> eyre::Result<Sources> {
    let packages = metadata
        .packages
        .iter()
        // Only a package from a registry or a git repository has a source.
        .filter(|package| package.source.is_none())
        .filter_map(|package| package.manifest_path.parent());
    // Sorted, which puts a directory before those inside it.
    let roots = std::iter::once(metadata.workspace_root.as_path())
        .chain(packages)
        .map(dunce::canonicalize)
        .collect::<std::io::Result<BTreeSet<PathBuf>>>()?;

    let mut build_output = Vec::new();
    for directory in [
        Some(&metadata.target_directory),
        metadata.build_directory.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        // Cargo keeps the `..` of a configured directory.
        let directory = directory.as_std_path().normalize();
        // Linux reports the files below a symbolic link by its path, and macOS by the real one.
        build_output.push(real_path(&directory)?);
        build_output.push(directory);
    }

    let (user_ignores, _) = ignore_files::from_environment(None).await;
    let mut sources = Sources {
        directories: Vec::new(),
        build_output,
    };
    for root in roots {
        // The rules of a project apply to the packages inside it as well.
        // A package that it ignores is a project of its own, such as a vendored checkout.
        if !sources.contain(&root, Some(FileType::Dir))? {
            let filter = filter(&root, &user_ignores).await?;
            sources.directories.push(Directory { root, filter });
        }
    }
    Ok(sources)
}

/// Returns the real path of `path`, whose last components may not exist yet.
fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    match (dunce::canonicalize(path), path.parent(), path.file_name()) {
        (Err(err), Some(parent), Some(name)) if err.kind() == ErrorKind::NotFound => {
            Ok(real_path(parent)?.join(name))
        }
        (result, _, _) => result,
    }
}

/// Returns the filter with the ignore rules of the project in `root`.
async fn filter(root: &Path, user_ignores: &[IgnoreFile]) -> eyre::Result<GlobsetFilterer> {
    let ignored_directories = IGNORED_DIRECTORIES
        .iter()
        // A glob matches one path, not what lies below it.
        .flat_map(|glob| [format!("{glob}/**"), glob.to_string()]);
    let ignores = IGNORED_FILES
        .iter()
        .map(ToString::to_string)
        .chain(ignored_directories)
        .map(|glob| (glob, None));

    let (mut ignore_files, _) = ignore_files::from_origin(root).await;
    ignore_files.extend_from_slice(user_ignores);

    Ok(GlobsetFilterer::new(root, [], ignores, [], ignore_files, []).await?)
}

#[cfg(test)]
mod tests {
    use cargo_metadata::MetadataCommand;
    use color_eyre::eyre;
    use googletest::prelude::*;
    use indoc::formatdoc;
    use normalize_path::NormalizePath as _;
    use std::path::Path;
    use tempfile::TempDir;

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
        let sources = super::sources(&metadata).await?;
        let workspace = dunce::canonicalize(workspace)?;

        let mut watched = Vec::new();
        for path in paths {
            if sources.contain(&workspace.join(path).normalize(), None)? {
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
        std::fs::write(&excludes, "local.rs")?;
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

        let paths = ["src/local.rs", "../shared/src/local.rs"];
        assert_that!(
            watched(&parent.path().join("app"), "target", &paths).await?,
            elements_are![eq(&"src/local.rs")]
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_package_is_watched_although_the_project_around_it_ignores_it() -> eyre::Result<()> {
        let workspace = tempfile::tempdir()?;
        write_package(
            workspace.path(),
            "app",
            r#"shared = { path = "vendor/shared" }"#,
        )?;
        write_package(&workspace.path().join("vendor/shared"), "shared", "")?;
        std::fs::write(workspace.path().join(".gitignore"), "/vendor")?;

        let paths = ["vendor/shared/src/lib.rs", "vendor/notes.md"];
        assert_that!(
            watched(workspace.path(), "target", &paths).await?,
            elements_are![eq(&"vendor/shared/src/lib.rs")]
        );
        Ok(())
    }

    /// Which of its two paths an event names depends on the platform.
    #[cfg(unix)]
    #[tokio::test]
    async fn build_output_behind_a_symbolic_link_starts_no_build() -> eyre::Result<()> {
        let parent = app_and_shared()?;
        let app = parent.path().join("app");
        std::fs::create_dir(parent.path().join("shared/cache"))?;
        std::os::unix::fs::symlink("../shared/cache", app.join("out"))?;
        let paths = [
            "out/doc/crates.js",
            "../shared/cache/doc/crates.js",
            "src/lib.rs",
        ];
        assert_that!(
            watched(&app, "../app/out", &paths).await?,
            elements_are![eq(&"src/lib.rs")]
        );
        Ok(())
    }

    #[tokio::test]
    async fn only_the_configured_target_directory_is_build_output() -> eyre::Result<()> {
        let workspace = tempfile::tempdir()?;
        write_package(workspace.path(), "demo", "")?;
        let paths = [
            "out/docs/doc/crates.js",
            "src/target/mod.rs",
            "target/notes.md",
        ];
        assert_that!(
            watched(workspace.path(), "out/docs", &paths).await?,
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
