//! Watches the files the docs can depend on.

use cargo_metadata::{Metadata, camino::Utf8Path};
use color_eyre::eyre;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Notify;
use watchexec::{Config, Watchexec};
use watchexec_filterer_globset::GlobsetFilterer;

/// Files that editors and tools write anywhere in a workspace.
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

/// Directories that version control keeps anywhere in a workspace.
const IGNORED_DIRECTORIES: &[&str] = &["**/.git", "**/.hg", "**/.svn"];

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
    // On macOS, events name the real path of a file, even below a watched symbolic link.
    let root = dunce::canonicalize(&metadata.workspace_root)?;
    config.filterer(filterer(metadata, &root).await?);
    config.pathset([root]);
    Ok(Watchexec::with_config(config)?)
}

/// Returns the filterer that passes the events of files the docs can depend on.
///
/// `root` is the real path of the workspace.
async fn filterer(metadata: &Metadata, root: &Path) -> eyre::Result<GlobsetFilterer> {
    // `cargo doc` writes to these, so watching them would let each build start the next one.
    let build_output = [
        Some(metadata.target_directory.as_path()),
        metadata.build_directory.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter_map(|directory| anchored_glob(&metadata.workspace_root, directory));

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

    let (project_ignores, _) = ignore_files::from_origin(root).await;
    let (user_ignores, _) = ignore_files::from_environment(None).await;

    let filterer = GlobsetFilterer::new(
        root,
        [],
        ignores,
        [],
        project_ignores.into_iter().chain(user_ignores),
        [],
    )
    .await?;
    Ok(filterer)
}

/// Returns the gitignore glob for exactly `directory`, or `None` if it lies outside `root`.
fn anchored_glob(root: &Utf8Path, directory: &Utf8Path) -> Option<String> {
    let relative = directory.strip_prefix(root).ok()?;
    let mut glob = String::new();
    for component in relative.components() {
        glob.push('/');
        // The name is literal, but a glob gives these characters a meaning.
        for character in component.as_str().chars() {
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
    use std::collections::HashMap;
    use watchexec::filter::Filterer as _;
    use watchexec_events::{Event, Priority, Tag};

    /// Returns those of `paths` whose events start a build in a workspace that has no
    /// `.gitignore` and builds into `target_directory`.
    async fn watched<'a>(target_directory: &str, paths: &[&'a str]) -> eyre::Result<Vec<&'a str>> {
        let workspace = tempfile::tempdir()?;
        std::fs::create_dir(workspace.path().join("src"))?;
        std::fs::write(workspace.path().join("src/lib.rs"), "")?;
        std::fs::write(
            workspace.path().join("Cargo.toml"),
            indoc::indoc! {r#"
                [package]
                name = "demo"
                edition = "2024"
            "#},
        )?;
        let metadata = MetadataCommand::new()
            .current_dir(workspace.path())
            .env("CARGO_TARGET_DIR", target_directory)
            .exec()?;
        let root = dunce::canonicalize(&metadata.workspace_root)?;
        let filterer = super::filterer(&metadata, &root).await?;

        let mut watched = Vec::new();
        for path in paths {
            let absolute = root.join(path);
            let event = Event {
                tags: vec![Tag::Path {
                    path: absolute,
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
        let paths = ["target", "target/doc/demo/index.html", "src/lib.rs"];
        assert_that!(
            watched("target", &paths).await?,
            elements_are![eq(&"src/lib.rs")]
        );
        Ok(())
    }

    #[tokio::test]
    async fn only_the_configured_target_directory_is_build_output() -> eyre::Result<()> {
        let paths = [
            "out/[docs]/doc/crates.js",
            "src/target/mod.rs",
            "target/notes.md",
        ];
        assert_that!(
            watched("out/[docs]", &paths).await?,
            elements_are![eq(&"src/target/mod.rs"), eq(&"target/notes.md")]
        );
        Ok(())
    }

    #[tokio::test]
    async fn version_control_and_editor_files_start_no_build() -> eyre::Result<()> {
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
            watched("target", &paths).await?,
            elements_are![eq(&"fixtures/example.db/schema.sql")]
        );
        Ok(())
    }
}
