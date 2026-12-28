//! Watches the files the docs can depend on.

use cargo_metadata::Metadata;
use color_eyre::eyre::{self, OptionExt as _};
use globset::{Glob, GlobSet};
use ignore_files::{IgnoreFile, IgnoreFilesFromOriginArgs, IgnoreFilter};
use notify::event::{CreateKind, EventKindMask, ModifyKind, RemoveKind};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc;
use walkdir::WalkDir;

/// The names of files that editors and tools write anywhere in a project.
const TEMPORARY_FILES: &[&str] = &[
    // Mac
    ".DS_Store",
    // Vim
    "*.sw?",
    "*.sw?x",
    // Emacs
    "#*#",
    ".#*",
    // Kate
    ".*.kate-swp",
    // SQLite
    "*.db",
    "*.db-*",
    // Rust
    "rustc-ice-*.txt",
];

/// The names of files that decide which files belong to the project.
const PROJECT_FILES: &[&str] = &["Cargo.toml", ".gitignore", ".hgignore", ".ignore"];

/// The directories in which version control keeps a repository.
const VERSION_CONTROL: &[&str] = &[".git", ".hg", ".svn"];

/// Whether the system watches a directory with everything below it at once.
///
/// Elsewhere, such as on Linux, each directory needs a watch of its own.
const WATCHES_TREES: bool = cfg!(any(windows, target_os = "macos"));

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
    projects: HashMap<PathBuf, IgnoreFilter>,
    /// `cargo doc` writes here, so watching it would let each build start the next one.
    build_output: Vec<PathBuf>,
    temporary_files: GlobSet,
}

impl Sources {
    /// Returns the innermost project around `path` and its rules.
    fn project_around<'a>(&'a self, path: &'a Path) -> Option<(&'a Path, &'a IgnoreFilter)> {
        path.ancestors()
            .find_map(|directory| Some((directory, self.projects.get(directory)?)))
    }

    /// Returns whether the docs can depend on the file or directory that goes by `name`.
    fn contain(&self, name: &Path, is_directory: bool) -> bool {
        let real = real_entry(name);
        if self
            .build_output
            .iter()
            .any(|output| real.starts_with(output))
        {
            return false;
        }
        // A file outside all projects is watched through a symbolic link in one of them.
        // Only its name tells in which.
        let Some((path, project, rules)) = [real.as_path(), name].into_iter().find_map(|path| {
            let (project, rules) = self.project_around(path)?;
            Some((path, project, rules))
        }) else {
            return false;
        };

        let inside = path.strip_prefix(project).unwrap_or(path);
        let is_version_control = inside
            .components()
            .any(|part| VERSION_CONTROL.iter().any(|name| part.as_os_str() == *name));
        let is_temporary = !is_directory
            && path
                .file_name()
                .is_some_and(|name| self.temporary_files.is_match(name));
        !is_version_control
            && !is_temporary
            && !rules
                .match_path_or_ancestors(path, is_directory)
                .is_ignore()
    }
}

/// What a change calls for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    /// The docs have to be built again.
    Source,
    /// So do they, and [`Watcher::update`] has to look at the project again first.
    Project,
}

/// Watches every directory with files that the docs can depend on.
pub struct Watcher {
    sources: Sources,
    backend: RecommendedWatcher,
    events: mpsc::UnboundedReceiver<notify::Result<Event>>,
}

impl Watcher {
    /// Starts to watch the workspace that `metadata` describes and its path dependencies.
    pub async fn new(metadata: &Metadata) -> eyre::Result<Self> {
        let (sender, events) = mpsc::unbounded_channel();
        // Without the reads of every source by `cargo doc`.
        let config = notify::Config::default().with_event_kinds(EventKindMask::CORE);
        let mut watcher = Self {
            sources: sources(metadata).await?,
            backend: RecommendedWatcher::new(sender, config)?,
            events,
        };
        watcher.watch_projects();
        Ok(watcher)
    }

    /// Watches the project that `metadata` describes in place of the one from before.
    ///
    /// If this fails, such as for a dependency that is gone again, that one stays.
    pub async fn update(&mut self, metadata: &Metadata) -> eyre::Result<()> {
        self.sources = sources(metadata).await?;
        self.watch_projects();
        Ok(())
    }

    /// Waits until a source has changed since the last call.
    pub async fn changed(&mut self) -> eyre::Result<Change> {
        let mut change = loop {
            if let Some(change) = self.next_change().await? {
                break change;
            }
        };
        // Saving takes an editor several steps, which are one change.
        let rest = async {
            loop {
                if let Some(next) = self.next_change().await? {
                    change = change.max(next);
                }
            }
        };
        tokio::time::timeout(Duration::from_millis(50), rest)
            .await
            .unwrap_or(Ok(()))
            .map(|()| change)
    }

    /// Waits for the next event and returns what it calls for, if anything.
    async fn next_change(&mut self) -> eyre::Result<Option<Change>> {
        let event = self.events.recv().await.ok_or_eyre("the watcher quit")?;
        let event = match event {
            Ok(event) => event,
            Err(err) => {
                warn(&err);
                return Ok(None);
            }
        };
        if event.need_rescan() {
            // The system dropped events, so anything can have changed.
            // A tree is still watched as a whole, while elsewhere new directories may lack a watch.
            if !WATCHES_TREES {
                self.watch_projects();
            }
            return Ok(Some(Change::Project));
        }

        let can_add_directory = matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_))
        );
        // Only the event can tell what a path was that is gone.
        let is_about_directory = matches!(
            event.kind,
            EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder)
        );
        let mut change = None;
        for path in &event.paths {
            let is_directory = is_about_directory || path.is_dir();
            if !self.sources.contain(path, is_directory) {
                continue;
            }
            let is_new_directory = is_directory && can_add_directory;
            if is_new_directory && !WATCHES_TREES {
                self.watch(path);
            }
            // A new directory can come with such files in it.
            let is_about_project = is_new_directory
                || PROJECT_FILES
                    .iter()
                    .any(|name| path.file_name().is_some_and(|file| file == *name));
            change = change.max(Some(if is_about_project {
                Change::Project
            } else {
                Change::Source
            }));
        }
        Ok(change)
    }

    fn watch_projects(&mut self) {
        let projects: Vec<PathBuf> = self.sources.projects.keys().cloned().collect();
        for project in projects {
            self.watch(&project);
        }
    }

    /// Watches `directory` and what lies below it, except for what is ignored.
    fn watch(&mut self, directory: &Path) {
        if WATCHES_TREES {
            if let Err(err) = self.backend.watch(directory, RecursiveMode::Recursive) {
                warn(&err);
            }
            return;
        }
        let mut entries = WalkDir::new(directory).follow_links(true).into_iter();
        while let Some(entry) = entries.next() {
            // Such as a link that leads nowhere.
            // A directory that cannot be read has failed to be watched before.
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_dir() {
                continue;
            }
            if !self.sources.contain(entry.path(), true) {
                entries.skip_current_dir();
                continue;
            }
            // The walk lists a directory after this, so it finds what the watch came too late for.
            if let Err(err) = self
                .backend
                .watch(entry.path(), RecursiveMode::NonRecursive)
            {
                warn(&err);
                if matches!(err.kind, notify::ErrorKind::MaxFilesWatch) {
                    return;
                }
                entries.skip_current_dir();
            }
        }
    }
}

fn warn(err: &notify::Error) {
    eprintln!("warning: changes may be missed: {err}");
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
    let temporary_files = TEMPORARY_FILES
        .iter()
        .map(|name| Glob::new(name))
        .collect::<Result<Vec<_>, _>>()?;
    let mut sources = Sources {
        projects: HashMap::new(),
        build_output,
        temporary_files: GlobSet::new(temporary_files)?,
    };

    let (user_ignores, _) = ignore_files::from_environment(None).await;
    let packages = metadata
        .packages
        .iter()
        // Only a package from a registry or a git repository has a source.
        .filter(|package| package.source.is_none())
        .filter_map(|package| package.manifest_path.parent())
        .map(dunce::canonicalize)
        // Sorted, which puts a directory before those inside it.
        .collect::<std::io::Result<BTreeSet<PathBuf>>>()?;
    // The workspace comes first, which makes it a project whatever lies around it.
    let workspace = dunce::canonicalize(&metadata.workspace_root)?;
    for directory in std::iter::once(workspace).chain(packages) {
        // The project around a package has the rules for it, unless it ignores the package.
        if !sources.contain(&directory, true) {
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

/// Returns the ignore rules for `project`, which are those of the repository around it.
///
/// A project that its repository ignores has only the rules inside it.
async fn rules(project: &Path, user_ignores: &[IgnoreFile]) -> std::io::Result<IgnoreFilter> {
    let repository = project.ancestors().find(|directory| {
        VERSION_CONTROL
            .iter()
            .any(|name| directory.join(name).exists())
    });
    if let Some(repository) = repository {
        let rules = rules_from(repository, project, user_ignores).await?;
        if !rules.match_path_or_ancestors(project, true).is_ignore() {
            return Ok(rules);
        }
    }
    rules_from(project, project, user_ignores).await
}

/// Reads the ignore files that apply to `project` from the directory `origin` on down.
async fn rules_from(
    origin: &Path,
    project: &Path,
    user_ignores: &[IgnoreFile],
) -> std::io::Result<IgnoreFilter> {
    let only = [project];
    let search =
        IgnoreFilesFromOriginArgs::new_unchecked(origin, only, std::iter::empty::<&Path>());
    // The search compares paths in the form that this gives them, which on Windows is `\\?\C:\…`.
    let search = search.canonicalise().await?;
    let (ignore_files, _) = ignore_files::from_origin(search).await;

    let mut rules = IgnoreFilter::empty(origin);
    for mut file in user_ignores.iter().cloned().chain(ignore_files) {
        // Those of the user apply in every repository, from its top.
        file.applies_in.get_or_insert_with(|| origin.to_path_buf());
        if let Err(err) = rules.add_file(&file).await {
            eprintln!("warning: failed to read {}: {err}", file.path.display());
        }
    }
    Ok(rules)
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
            if sources.contain(&parent.join(name), false) {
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

    /// The rules are those of the repository, wherever in it the workspace and its dependencies are.
    #[tokio::test]
    async fn the_repository_around_a_project_has_its_ignore_rules() -> eyre::Result<()> {
        let repository = app_and_shared()?;
        std::fs::create_dir_all(repository.path().join(".git/info"))?;
        std::fs::write(repository.path().join(".git/info/exclude"), "scratch.rs")?;
        std::fs::write(repository.path().join(".gitignore"), "*.log\ntarget/")?;
        std::fs::write(repository.path().join("shared/.gitignore"), "!kept.log")?;
        std::fs::create_dir(repository.path().join("shared/target"))?;

        let names = [
            "app/run.log",
            "app/src/scratch.rs",
            "app/src/lib.rs",
            "shared/run.log",
            "shared/kept.log",
            "shared/target/debug/shared.d",
            "shared/src/lib.rs",
        ];
        assert_that!(
            accepted(repository.path(), "target", &names).await?,
            elements_are![
                eq(&"app/src/lib.rs"),
                eq(&"shared/kept.log"),
                eq(&"shared/src/lib.rs")
            ]
        );
        Ok(())
    }

    /// A dependency that the repository ignores as a whole, such as a vendored one, is still a
    /// source.
    #[tokio::test]
    async fn a_path_dependency_that_its_repository_ignores_is_watched() -> eyre::Result<()> {
        let repository = app_and_shared()?;
        std::fs::create_dir(repository.path().join(".git"))?;
        std::fs::write(repository.path().join(".gitignore"), "/shared")?;
        std::fs::write(repository.path().join("shared/.gitignore"), "*.log")?;

        let names = ["shared/src/lib.rs", "shared/run.log"];
        assert_that!(
            accepted(repository.path(), "target", &names).await?,
            elements_are![eq(&"shared/src/lib.rs")]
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

    /// The rule is for a directory, and what is gone is none any more.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn deleting_an_ignored_directory_starts_no_build() -> eyre::Result<()> {
        let parent = tempfile::tempdir()?;
        let app = parent.path().join("app");
        write_package(&app, "app", "")?;
        std::fs::write(app.join(".gitignore"), "generated/")?;
        std::fs::create_dir(app.join("generated"))?;
        let metadata = MetadataCommand::new().current_dir(&app).exec()?;
        let mut watcher = super::Watcher::new(&metadata).await?;

        std::fs::remove_dir(app.join("generated"))?;
        assert_that!(watcher.next_change().await?, none());
        std::fs::remove_dir_all(app.join("src"))?;
        watcher.changed().await?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_new_ignore_rule_applies() -> eyre::Result<()> {
        let parent = tempfile::tempdir()?;
        let app = parent.path().join("app");
        write_package(&app, "app", "")?;
        let metadata = MetadataCommand::new().current_dir(&app).exec()?;
        let mut watcher = super::Watcher::new(&metadata).await?;

        std::fs::write(app.join(".gitignore"), "notes.md")?;
        assert_that!(watcher.changed().await?, eq(super::Change::Project));
        watcher.update(&metadata).await?;
        std::fs::write(app.join("notes.md"), "")?;
        assert_that!(watcher.next_change().await?, none());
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
