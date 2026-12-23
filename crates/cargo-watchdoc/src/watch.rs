//! Watches the files the docs can depend on.

use cargo_metadata::Metadata;
use color_eyre::eyre;
use ignore_files::IgnoreFile;
use std::collections::{BTreeSet, HashMap};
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

/// The files the docs can depend on.
///
/// A directory has one real path but many names, through symbolic links and `..`, and the platform
/// decides which of them an event carries.
/// So every path in here is a real one, and a file is looked up below the real path of its
/// directory.
#[derive(Debug)]
struct Sources {
    /// The ignore rules of every project, by its directory.
    ///
    /// A project is the workspace or a path dependency.
    /// A dependency inside another project belongs to that one, unless it is ignored there.
    projects: HashMap<PathBuf, GlobsetFilterer>,
    /// `cargo doc` writes here, so watching it would let each build start the next one.
    build_output: Vec<PathBuf>,
}

impl Sources {
    /// Returns the rules of the innermost project around `path`.
    fn rules_for(&self, path: &Path) -> Option<&GlobsetFilterer> {
        path.ancestors()
            .find_map(|directory| self.projects.get(directory))
    }

    /// Returns whether the docs can depend on the file that an event calls `name`.
    fn contain(&self, name: &Path, file_type: Option<FileType>) -> Result<bool, RuntimeError> {
        let real = real_entry(name);
        if self
            .build_output
            .iter()
            .any(|output| real.starts_with(output))
        {
            return Ok(false);
        }
        // A file outside all projects is watched through a symbolic link in one of them.
        // Only its name tells in which.
        let Some((path, rules)) = [real.as_path(), name]
            .into_iter()
            .find_map(|path| Some((path, self.rules_for(path)?)))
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
        rules.check_event(&event, Priority::Normal)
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
    config.pathset(sources.projects.keys().cloned());
    config.filterer(sources);
    Ok(Watchexec::with_config(config)?)
}

/// Finds the projects and the build output of the workspace that `metadata` describes.
async fn sources(metadata: &Metadata) -> eyre::Result<Sources> {
    let build_output = [
        Some(&metadata.target_directory),
        metadata.build_directory.as_ref(),
    ]
    .into_iter()
    .flatten()
    .map(|directory| real_path(directory.as_std_path()))
    .collect();

    let (user_ignores, _) = ignore_files::from_environment(None).await;
    // The workspace comes first, which makes it a project whatever lies around it.
    let workspace = dunce::canonicalize(&metadata.workspace_root)?;
    let workspace_rules = rules(&workspace, &user_ignores).await?;
    let mut sources = Sources {
        projects: HashMap::from([(workspace, workspace_rules)]),
        build_output,
    };

    let packages = metadata
        .packages
        .iter()
        // Only a package from a registry or a git repository has a source.
        .filter(|package| package.source.is_none())
        .filter_map(|package| package.manifest_path.parent())
        .map(dunce::canonicalize)
        // Sorted, which puts a directory before those inside it.
        .collect::<std::io::Result<BTreeSet<PathBuf>>>()?;
    for directory in packages {
        // The project around a package has the rules for it, unless it ignores the package.
        if !sources.contain(&directory, Some(FileType::Dir))? {
            let rules = rules(&directory, &user_ignores).await?;
            sources.projects.insert(directory, rules);
        }
    }
    Ok(sources)
}

/// Returns the real path of `path`, of which only the first components have to exist.
///
/// An event can name a file that is gone, and cargo a directory that it has yet to create.
fn real_path(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| real_entry(path))
}

/// Returns `path` below the real path of its directory.
///
/// Unlike [`real_path`], this does not follow `path` itself, because a change of a symbolic link is
/// not one of its target.
fn real_entry(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(directory), Some(name)) => real_path(directory).join(name),
        _ => path.to_path_buf(),
    }
}

/// Returns the ignore rules of the project in `directory`.
async fn rules(directory: &Path, user_ignores: &[IgnoreFile]) -> eyre::Result<GlobsetFilterer> {
    let ignored_directories = IGNORED_DIRECTORIES
        .iter()
        // A glob matches one path, not what lies below it.
        .flat_map(|glob| [format!("{glob}/**"), glob.to_string()]);
    let ignores = IGNORED_FILES
        .iter()
        .map(ToString::to_string)
        .chain(ignored_directories)
        .map(|glob| (glob, None));

    let (mut ignore_files, _) = ignore_files::from_origin(directory).await;
    ignore_files.extend_from_slice(user_ignores);

    Ok(GlobsetFilterer::new(directory, [], ignores, [], ignore_files, []).await?)
}

#[cfg(test)]
mod tests {
    use cargo_metadata::MetadataCommand;
    use color_eyre::eyre;
    use googletest::prelude::*;
    use indoc::{formatdoc, indoc};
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

    /// Returns those of `names` whose events start a build of the workspace `app` in `parent`.
    ///
    /// The names are relative to `parent`, and `target_directory` to the workspace.
    async fn accepted<'a>(
        parent: &Path,
        target_directory: &str,
        names: &[&'a str],
    ) -> eyre::Result<Vec<&'a str>> {
        let metadata = MetadataCommand::new()
            .current_dir(parent.join("app"))
            .env("CARGO_TARGET_DIR", target_directory)
            .exec()?;
        let sources = super::sources(&metadata).await?;
        // An event names a file below the real path of a watched directory.
        let parent = dunce::canonicalize(parent)?;

        let mut accepted = Vec::new();
        for name in names {
            if sources.contain(&parent.join(name), None)? {
                accepted.push(*name);
            }
        }
        Ok(accepted)
    }

    /// A build that sees its own output as a change would start the next build forever.
    #[tokio::test]
    async fn build_output_starts_no_build() -> eyre::Result<()> {
        let parent = tempfile::tempdir()?;
        write_package(&parent.path().join("app"), "app", "")?;
        let names = [
            "app/out/[docs]",
            "app/out/[docs]/doc/crates.js",
            "app/src/target/mod.rs",
            "app/target/notes.md",
        ];
        assert_that!(
            accepted(parent.path(), "out/[docs]", &names).await?,
            elements_are![eq(&"app/src/target/mod.rs"), eq(&"app/target/notes.md")]
        );
        Ok(())
    }

    /// Cargo reports the directory with its `..`, and creates it only with the first build.
    #[tokio::test]
    async fn build_output_in_a_path_dependency_starts_no_build() -> eyre::Result<()> {
        let parent = app_and_shared()?;
        let names = ["shared/out/doc/crates.js", "shared/src/lib.rs"];
        assert_that!(
            accepted(parent.path(), "../shared/out", &names).await?,
            elements_are![eq(&"shared/src/lib.rs")]
        );
        Ok(())
    }

    /// Linux can report the output by either of its names.
    #[cfg(unix)]
    #[tokio::test]
    async fn build_output_behind_a_symbolic_link_starts_no_build() -> eyre::Result<()> {
        let parent = app_and_shared()?;
        std::fs::create_dir(parent.path().join("shared/cache"))?;
        std::os::unix::fs::symlink("../shared/cache", parent.path().join("app/out"))?;
        let names = [
            "app/out/doc/crates.js",
            "shared/cache/doc/crates.js",
            "shared/src/lib.rs",
        ];
        assert_that!(
            accepted(parent.path(), "out", &names).await?,
            elements_are![eq(&"shared/src/lib.rs")]
        );
        Ok(())
    }

    /// The workspace ignores a file name and the directory of one of its two path dependencies,
    /// which makes that one a project of its own.
    #[tokio::test]
    async fn a_project_has_the_rules_for_the_packages_it_does_not_ignore() -> eyre::Result<()> {
        let parent = tempfile::tempdir()?;
        let app = parent.path().join("app");
        write_package(
            &app,
            "app",
            indoc! {r#"
                inner = { path = "inner" }
                shared = { path = "vendor/shared" }
            "#},
        )?;
        write_package(&app.join("inner"), "inner", "")?;
        write_package(&app.join("vendor/shared"), "shared", "")?;
        std::fs::write(
            app.join(".gitignore"),
            indoc! {"
                /vendor
                local.rs
            "},
        )?;

        let names = [
            "app/inner/src/local.rs",
            "app/vendor/notes.md",
            "app/vendor/shared/src/local.rs",
        ];
        assert_that!(
            accepted(parent.path(), "target", &names).await?,
            elements_are![eq(&"app/vendor/shared/src/local.rs")]
        );
        Ok(())
    }

    /// The library around the workspace ignores a file name.
    #[tokio::test]
    async fn the_workspace_is_a_project_whatever_lies_around_it() -> eyre::Result<()> {
        let parent = tempfile::tempdir()?;
        write_package(parent.path(), "library", "")?;
        write_package(
            &parent.path().join("app"),
            "app",
            r#"library = { path = ".." }"#,
        )?;
        std::fs::write(parent.path().join(".gitignore"), "local.rs")?;

        let names = ["app/src/local.rs", "src/local.rs"];
        assert_that!(
            accepted(parent.path(), "target", &names).await?,
            elements_are![eq(&"app/src/local.rs")]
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

        let names = ["app/src/local.rs", "shared/src/local.rs"];
        assert_that!(
            accepted(parent.path(), "target", &names).await?,
            elements_are![eq(&"app/src/local.rs")]
        );
        Ok(())
    }

    /// The workspace ignores the link to the dependency, whose files Linux can report through it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_is_looked_up_by_its_real_path() -> eyre::Result<()> {
        let parent = tempfile::tempdir()?;
        let app = parent.path().join("app");
        write_package(&app, "app", r#"shared = { path = "vendor/shared" }"#)?;
        write_package(&parent.path().join("shared"), "shared", "")?;
        std::fs::create_dir(app.join("vendor"))?;
        std::os::unix::fs::symlink("../../shared", app.join("vendor/shared"))?;
        std::fs::write(app.join(".gitignore"), "/vendor")?;

        let names = [
            "app/vendor/shared/src/lib.rs",
            "shared/src/lib.rs",
            "app/vendor/notes.md",
        ];
        assert_that!(
            accepted(parent.path(), "target", &names).await?,
            elements_are![
                eq(&"app/vendor/shared/src/lib.rs"),
                eq(&"shared/src/lib.rs")
            ]
        );
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_symbolic_link_is_not_its_target() -> eyre::Result<()> {
        let parent = tempfile::tempdir()?;
        let app = parent.path().join("app");
        write_package(&app, "app", "")?;
        // A source that leads to an ignored file, and build output that leads to the sources.
        std::fs::write(app.join(".gitignore"), "/local.md")?;
        std::fs::write(app.join("local.md"), "")?;
        std::os::unix::fs::symlink("local.md", app.join("README.md"))?;
        std::fs::create_dir(app.join("target"))?;
        std::os::unix::fs::symlink("../src", app.join("target/include"))?;

        let names = ["app/README.md", "app/local.md", "app/target/include"];
        assert_that!(
            accepted(parent.path(), "target", &names).await?,
            elements_are![eq(&"app/README.md")]
        );
        Ok(())
    }

    /// Linux also watches what a symbolic link in a project leads to.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_outside_all_projects_is_looked_up_by_its_name() -> eyre::Result<()> {
        let parent = tempfile::tempdir()?;
        let app = parent.path().join("app");
        write_package(&app, "app", "")?;
        std::fs::create_dir(parent.path().join("elsewhere"))?;
        std::os::unix::fs::symlink("../../elsewhere", app.join("src/linked"))?;
        std::fs::write(app.join(".gitignore"), "local.rs")?;

        let names = ["app/src/linked/mod.rs", "app/src/linked/local.rs"];
        assert_that!(
            accepted(parent.path(), "target", &names).await?,
            elements_are![eq(&"app/src/linked/mod.rs")]
        );
        Ok(())
    }

    #[tokio::test]
    async fn version_control_and_editor_files_start_no_build() -> eyre::Result<()> {
        let parent = tempfile::tempdir()?;
        write_package(&parent.path().join("app"), "app", "")?;
        let names = [
            "app/.git",
            "app/.git/index",
            "app/vendored/.git/HEAD",
            "app/src/.lib.rs.swp",
            "app/.DS_Store",
            "app/cache.db",
            "app/fixtures/example.db/schema.sql",
        ];
        assert_that!(
            accepted(parent.path(), "target", &names).await?,
            elements_are![eq(&"app/fixtures/example.db/schema.sql")]
        );
        Ok(())
    }
}
