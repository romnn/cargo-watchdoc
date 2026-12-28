//! Runs `cargo watchdoc` on a small project and checks what its user gets to see.

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use googletest::prelude::*;
use indoc::indoc;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Generous, because a busy CI runner can take this long for one `cargo doc`.
const BUILD_TIMEOUT: Duration = Duration::from_mins(2);

/// A running `cargo watchdoc`, stopped on drop.
struct Watchdoc {
    process: Child,
    output: mpsc::Receiver<String>,
}

impl Watchdoc {
    fn start(directory: &Path, args: &[&str]) -> eyre::Result<Self> {
        Self::spawn(&mut Self::command(directory, args))
    }

    fn command(directory: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-watchdoc"));
        command
            .arg("watchdoc")
            .args(args)
            .current_dir(directory)
            // CI asks for colors, whose codes would hide how a line starts.
            .env("CARGO_TERM_COLOR", "never")
            .stderr(Stdio::piped());
        command
    }

    fn spawn(command: &mut Command) -> eyre::Result<Self> {
        let mut process = command.spawn()?;
        let stderr = process.stderr.take().ok_or_eyre("stderr is piped")?;

        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("{line}");
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self { process, output })
    }

    /// Waits for a line that starts with `prefix` and returns the rest of it.
    fn wait_for(&self, prefix: &str) -> eyre::Result<String> {
        loop {
            let line = self
                .output
                .recv_timeout(BUILD_TIMEOUT)
                .wrap_err_with(|| format!("no line starts with {prefix:?}"))?;
            if let Some(rest) = line.strip_prefix(prefix) {
                return Ok(rest.trim().to_string());
            }
        }
    }

    /// Waits for the next build and returns the address of its docs.
    fn wait_for_docs(&self) -> eyre::Result<String> {
        self.wait_for("docs are up to date at")
    }
}

impl Drop for Watchdoc {
    fn drop(&mut self) {
        self.process.kill().ok();
        self.process.wait().ok();
    }
}

fn wait_until(condition: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + BUILD_TIMEOUT;
    while !condition() {
        assert_that!(std::time::Instant::now(), lt(deadline));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Returns the whole response, headers included.
fn get(url: &str) -> eyre::Result<String> {
    let address = url.strip_prefix("http://").ok_or_eyre("not an address")?;
    let (host, path) = address.split_once('/').unwrap_or((address, ""));
    let mut stream = TcpStream::connect(host)?;
    write!(stream, "GET /{path} HTTP/1.0\r\n\r\n")?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

/// Creates a library in `directory` whose docs consist of `docs`.
fn write_library(directory: &Path, manifest: &str, docs: &str) -> eyre::Result<()> {
    std::fs::create_dir_all(directory.join("src"))?;
    std::fs::write(directory.join("Cargo.toml"), manifest)?;
    write_docs(directory, docs)
}

/// Changes one file only, because each change can start a build of its own.
fn write_docs(library: &Path, docs: &str) -> eyre::Result<()> {
    std::fs::write(library.join("src/lib.rs"), format!("//! {docs}"))?;
    Ok(())
}

const MANIFEST: &str = indoc! {r#"
    [package]
    name = "demo-lib"
    edition = "2024"
"#};

/// The edit is in a path dependency outside the workspace, whose docs are served as well.
#[test]
fn an_edit_shows_up_in_the_served_docs() -> eyre::Result<()> {
    let parent = tempfile::tempdir()?;
    let shared = parent.path().join("shared");
    write_library(
        &shared,
        indoc! {r#"
            [package]
            name = "shared"
            edition = "2024"
        "#},
        "Before the edit.",
    )?;
    let app = parent.path().join("app");
    write_library(
        &app,
        indoc! {r#"
            [package]
            name = "app"
            edition = "2024"

            [dependencies]
            shared = { path = "../shared" }
        "#},
        "The app.",
    )?;
    // Outside the watched directories, so that only the edit can start another build.
    let target = parent.path().join("target");
    let target = target.to_str().ok_or_eyre("a temporary path in UTF-8")?;

    let watchdoc = Watchdoc::start(&app, &["--", "--target-dir", target])?;
    let address = watchdoc.wait_for("Serving docs at:")?;
    assert_that!(watchdoc.wait_for_docs()?, eq(&format!("{address}/app/")));

    let docs = format!("{address}/shared/");
    let page = get(&docs)?;
    assert_that!(page, contains_substring("Before the edit."));
    // A browser may not reuse a page from before the edit.
    assert_that!(page, contains_substring("cache-control: no-store"));

    // An open page reloads once its revision is no longer the current one.
    let (_, revision) = page
        .split_once("data-revision='")
        .ok_or_eyre("no revision")?;
    let (revision, _) = revision.split_once('\'').ok_or_eyre("no revision")?;
    let current = format!("{address}/_watchdoc/revision");
    assert_that!(get(&current)?, ends_with(revision));

    write_docs(&shared, "After the edit.")?;
    // A build can start while the file is still empty.
    while !get(&docs)?.contains("After the edit.") {
        watchdoc.wait_for_docs()?;
    }
    assert_that!(get(&current)?, not(ends_with(revision)));
    Ok(())
}

#[test]
fn the_docs_appear_once_a_broken_project_builds() -> eyre::Result<()> {
    let project = tempfile::tempdir()?;
    write_library(project.path(), MANIFEST, "\npub fn broken( {")?;
    let watchdoc = Watchdoc::start(project.path(), &[])?;
    let address = watchdoc.wait_for("Serving docs at:")?;
    watchdoc.wait_for("error: could not document")?;

    // The page does not send the browser anywhere, only the script reloads it.
    let page = get(&address)?;
    assert_that!(page, starts_with("HTTP/1.0 503"));
    assert_that!(page, not(contains_substring("http-equiv")));

    write_docs(project.path(), "Fixed.")?;
    assert_that!(
        get(&watchdoc.wait_for_docs()?)?,
        contains_substring("Fixed.")
    );
    assert_that!(get(&address)?, contains_substring("location: /demo_lib/"));
    Ok(())
}

#[test]
fn a_new_path_dependency_is_watched() -> eyre::Result<()> {
    let parent = tempfile::tempdir()?;
    let shared = parent.path().join("shared");
    write_library(
        &shared,
        indoc! {r#"
            [package]
            name = "shared"
            edition = "2024"
        "#},
        "Before the edit.",
    )?;
    let app = parent.path().join("app");
    write_library(&app, MANIFEST, "The app.")?;
    // Cargo writes these as well, and only the edits may start a build.
    std::fs::write(app.join(".gitignore"), "/target\nCargo.lock")?;
    let watchdoc = Watchdoc::start(&app, &[])?;
    let address = watchdoc.wait_for("Serving docs at:")?;
    watchdoc.wait_for_docs()?;

    let dependency = indoc! {r#"
        [dependencies]
        shared = { path = "../shared" }
    "#};
    std::fs::write(app.join("Cargo.toml"), format!("{MANIFEST}{dependency}"))?;
    let docs = format!("{address}/shared/");
    wait_until(|| get(&docs).is_ok_and(|page| page.contains("Before the edit.")));

    write_docs(&shared, "After the edit.")?;
    wait_until(|| get(&docs).is_ok_and(|page| page.contains("After the edit.")));
    Ok(())
}

/// Cargo cannot describe the workspace until the last file of the new member is there.
/// Only then does it tell of the dependency outside the workspace.
#[test]
fn a_new_workspace_member_is_watched() -> eyre::Result<()> {
    let parent = tempfile::tempdir()?;
    let shared = parent.path().join("shared");
    write_library(
        &shared,
        indoc! {r#"
            [package]
            name = "shared"
            edition = "2024"
        "#},
        "Before the edit.",
    )?;
    let workspace = parent.path().join("workspace");
    write_library(&workspace.join("crates/demo-lib"), MANIFEST, "The first.")?;
    let manifest = indoc! {r#"
        [workspace]
        members = ["crates/*"]
        resolver = "3"
    "#};
    std::fs::write(workspace.join("Cargo.toml"), manifest)?;
    // Cargo writes these as well, and only the edits may start a build.
    std::fs::write(workspace.join(".gitignore"), "/target\nCargo.lock")?;
    let watchdoc = Watchdoc::start(&workspace, &[])?;
    let address = watchdoc.wait_for("Serving docs at:")?;
    watchdoc.wait_for_docs()?;

    let member = workspace.join("crates/added");
    std::fs::create_dir(&member)?;
    watchdoc.wait_for("error:")?;
    std::fs::create_dir(member.join("src"))?;
    let manifest = indoc! {r#"
        [package]
        name = "added"
        edition = "2024"

        [dependencies]
        shared = { path = "../../../shared" }
    "#};
    std::fs::write(member.join("Cargo.toml"), manifest)?;
    watchdoc.wait_for("  no targets specified in the manifest")?;
    write_docs(&member, "The second.")?;
    let docs = format!("{address}/shared/");
    wait_until(|| get(&docs).is_ok_and(|page| page.contains("Before the edit.")));

    write_docs(&shared, "After the edit.")?;
    wait_until(|| get(&docs).is_ok_and(|page| page.contains("After the edit.")));
    Ok(())
}

/// Cargo decides where the docs go: here by a library name, a target directory, and a package that
/// is not the first of the workspace. The command does not run in the project.
#[test]
fn the_address_is_where_cargo_wrote_the_docs() -> eyre::Result<()> {
    let workspace = tempfile::tempdir()?;
    std::fs::write(
        workspace.path().join("Cargo.toml"),
        indoc! {r#"
            [workspace]
            resolver = "3"
            members = ["base", "my-app"]
        "#},
    )?;
    write_library(
        &workspace.path().join("my-app"),
        indoc! {r#"
            [package]
            name = "my-app"
            edition = "2024"

            [lib]
            name = "renamed"

            [dependencies]
            base = { path = "../base" }
        "#},
        "The app.",
    )?;
    write_library(
        &workspace.path().join("base"),
        indoc! {r#"
            [package]
            name = "base"
            edition = "2024"
        "#},
        "Shared code.",
    )?;

    let elsewhere = tempfile::tempdir()?;
    let manifest = workspace.path().join("Cargo.toml");
    let watchdoc = Watchdoc::start(
        elsewhere.path(),
        &[
            "--theme",
            "auto-ayu",
            "--",
            "--manifest-path",
            manifest.to_str().ok_or_eyre("a temporary path in UTF-8")?,
            "--target-dir=out",
            "--message-format=short",
            "-p",
            "my-app",
        ],
    )?;
    let docs = watchdoc.wait_for_docs()?;
    assert_that!(docs, ends_with("/renamed/"));

    let page = get(&docs)?;
    assert_that!(page, contains_substring("The app."));
    // The theme is applied before the page shows.
    let (head, _) = page.split_once("</head>").ok_or_eyre("no head")?;
    assert_that!(
        head,
        contains_substring("data-light='light' data-dark='ayu'")
    );
    Ok(())
}

/// Cargo has deleted the docs on the disk by the time the build fails.
/// The version, which is part of how cargo names the package, changes after the start.
#[test]
fn a_failed_build_keeps_the_docs() -> eyre::Result<()> {
    let project = tempfile::tempdir()?;
    write_library(project.path(), MANIFEST, "It works.")?;
    let watchdoc = Watchdoc::start(project.path(), &[])?;
    let address = watchdoc.wait_for("Serving docs at:")?;
    let revision = format!("{address}/_watchdoc/revision");
    let docs = watchdoc.wait_for_docs()?;
    let manifest = project.path().join("Cargo.toml");
    std::fs::write(manifest, format!("{MANIFEST}version = \"0.2.0\"\n"))?;
    wait_until(|| get(&docs).is_ok_and(|page| page.contains("0.2.0")));

    std::fs::write(project.path().join("src/lib.rs"), "pub fn broken( {")?;
    watchdoc.wait_for("files changed")?;
    watchdoc.wait_for("error: could not document")?;
    wait_until(|| get(&revision).is_ok_and(|response| response.contains("x-last-build: failed")));
    let page = get(&docs)?;
    assert_that!(page, starts_with("HTTP/1.0 200"));
    assert_that!(page, contains_substring("It works."));
    let without_slash = docs.trim_end_matches('/');
    assert_that!(
        get(without_slash)?,
        contains_substring("location: /demo_lib/")
    );

    write_docs(project.path(), "It works again.")?;
    watchdoc.wait_for_docs()?;
    assert_that!(get(&docs)?, contains_substring("It works again."));
    assert_that!(get(&revision)?, contains_substring("x-last-build: ok"));
    Ok(())
}

/// Cargo writes the docs of both to the same place, so each build deletes the docs of the other.
#[test]
fn instances_with_different_arguments_run_side_by_side() -> eyre::Result<()> {
    let project = tempfile::tempdir()?;
    write_library(project.path(), MANIFEST, "Before.")?;
    let instances = [
        Watchdoc::start(project.path(), &[])?,
        Watchdoc::start(project.path(), &["--", "--document-private-items"])?,
    ];
    let mut addresses = Vec::new();
    for instance in &instances {
        addresses.push(instance.wait_for_docs()?);
    }

    write_docs(project.path(), "After.")?;
    for docs in &addresses {
        wait_until(|| get(docs).is_ok_and(|page| page.contains("After.")));
    }
    Ok(())
}

/// The cargo of a build script has a target directory of its own, not the one that is in use.
#[test]
fn a_build_script_can_run_cargo() -> eyre::Result<()> {
    let project = tempfile::tempdir()?;
    write_library(project.path(), MANIFEST, "Built with a helper.")?;
    let helper = project.path().join("helper");
    write_library(
        &helper,
        indoc! {r#"
            [package]
            name = "helper"
            edition = "2024"

            [workspace]
        "#},
        "The helper.",
    )?;
    let build_script = indoc! {r#"
        fn main() {
            println!("cargo:rerun-if-changed=build.rs");
            let status = std::process::Command::new(std::env::var("CARGO").unwrap())
                .args(["check", "--manifest-path", "helper/Cargo.toml"])
                .status()
                .unwrap();
            assert!(status.success());
            assert!(std::path::Path::new("helper/target").exists());
        }
    "#};
    std::fs::write(project.path().join("build.rs"), build_script)?;

    let watchdoc = Watchdoc::start(project.path(), &[])?;
    let docs = watchdoc.wait_for_docs()?;
    assert_that!(get(&docs)?, contains_substring("Built with a helper."));
    Ok(())
}

/// An ignored directory is not watched, so it does no harm that it cannot be, and a directory that
/// is new is watched.
#[cfg(unix)]
#[test]
fn directories_are_watched_unless_they_are_ignored() -> eyre::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let project = tempfile::tempdir()?;
    write_library(project.path(), MANIFEST, "Before.")?;
    std::fs::write(
        project.path().join(".gitignore"),
        "/target\nCargo.lock\ndata-*",
    )?;
    let data = ["data-1", "data-2", "data-3"].map(|name| project.path().join(name));
    for directory in &data {
        std::fs::create_dir(directory)?;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o000))?;
    }

    let watchdoc = Watchdoc::start(project.path(), &[])?;
    watchdoc.wait_for("Serving docs at:")?;
    let line = watchdoc.output.recv_timeout(BUILD_TIMEOUT)?;
    assert_that!(line, not(starts_with("warning: changes may be missed")));
    let docs = watchdoc.wait_for_docs()?;

    let pages = project.path().join("src/pages");
    std::fs::create_dir(&pages)?;
    std::fs::write(pages.join("page.md"), "First.")?;
    watchdoc.wait_for_docs()?;
    write_docs(
        project.path(),
        "Before.\n#![doc = include_str!(\"pages/page.md\")]",
    )?;
    watchdoc.wait_for_docs()?;
    assert_that!(get(&docs)?, contains_substring("First."));
    std::fs::write(pages.join("page.md"), "Second.")?;
    watchdoc.wait_for_docs()?;
    assert_that!(get(&docs)?, contains_substring("Second."));

    // Lets the temporary directory go.
    for directory in &data {
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Ctrl-C reaches the process group of `cargo watchdoc`, which the browser is not in.
#[cfg(unix)]
#[test]
fn the_browser_outlives_an_interrupt() -> eyre::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::process::CommandExt as _;

    let project = tempfile::tempdir()?;
    write_library(project.path(), MANIFEST, "It works.")?;
    let browser = project.path().join("browser");
    let script = indoc! {r#"
        #!/bin/sh
        echo "$1" > "$0-started"
        sleep 2
        mv "$0-started" "$0-survived"
    "#};
    std::fs::write(&browser, script)?;
    std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o700))?;

    let mut command = Watchdoc::command(project.path(), &["--open"]);
    command.env("BROWSER", &browser).process_group(0);
    let mut watchdoc = Watchdoc::spawn(&mut command)?;
    let docs = watchdoc.wait_for_docs()?;
    let started = project.path().join("browser-started");
    let survived = project.path().join("browser-survived");
    wait_until(|| started.exists());

    let group = format!("-{}", watchdoc.process.id());
    let interrupt = Command::new("kill").args(["-INT", "--", &group]).status()?;
    assert_that!(interrupt.success(), eq(true));
    assert_that!(watchdoc.process.wait()?.success(), eq(true));
    wait_until(|| survived.exists());
    assert_that!(std::fs::read_to_string(survived)?.trim(), eq(&docs));
    Ok(())
}
