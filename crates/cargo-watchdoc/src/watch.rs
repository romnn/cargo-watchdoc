//! Decides which file events lead to a new build.

use cargo_metadata::{Metadata, camino::Utf8Path};
use color_eyre::eyre;
use watchexec_filterer_globset::GlobsetFilterer;

/// Files and directories that editors, tools and version control write anywhere in a workspace.
const IGNORED_NAMES: &[&str] = &[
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
    // Version control
    ".git",
    ".hg",
    ".svn",
    // SQLite
    "*.db",
    "*.db-*",
    // Rust
    "rustc-ice-*.txt",
];

/// Returns the filterer that passes the events of files the docs can depend on.
pub async fn filterer(metadata: &Metadata) -> eyre::Result<GlobsetFilterer> {
    let root = metadata.workspace_root.as_std_path();

    // `cargo doc` writes to these, so watching them would let each build start the next one.
    let build_output = [
        Some(metadata.target_directory.as_path()),
        metadata.build_directory.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter_map(|directory| anchored_glob(&metadata.workspace_root, directory));

    let ignores = IGNORED_NAMES
        .iter()
        .map(|name| format!("**/{name}"))
        .chain(build_output)
        // A glob matches one path, not what lies below it.
        .flat_map(|glob| [format!("{glob}/**"), glob])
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
    // Globs separate directories with `/` on every platform and read `\` as an escape.
    let relative = relative
        .as_str()
        .replace(std::path::MAIN_SEPARATOR_STR, "/");
    Some(format!("/{relative}"))
}

#[cfg(test)]
mod tests {
    use cargo_metadata::MetadataCommand;
    use color_eyre::eyre;
    use googletest::prelude::*;
    use std::{collections::HashMap, path::Path};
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
        let filterer = super::filterer(&metadata).await?;

        let mut watched = Vec::new();
        for path in paths {
            let absolute = metadata.workspace_root.as_std_path().join(Path::new(path));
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
            "out/docs/doc/crates.js",
            "src/target/mod.rs",
            "target/notes.md",
        ];
        assert_that!(
            watched("out/docs", &paths).await?,
            elements_are![eq(&"src/target/mod.rs"), eq(&"target/notes.md")]
        );
        Ok(())
    }

    #[tokio::test]
    async fn version_control_and_editor_files_start_no_build() -> eyre::Result<()> {
        let paths = [
            ".git/index",
            "vendored/.git/HEAD",
            "src/.lib.rs.swp",
            ".DS_Store",
            "README.md",
        ];
        assert_that!(
            watched("target", &paths).await?,
            elements_are![eq(&"README.md")]
        );
        Ok(())
    }
}
