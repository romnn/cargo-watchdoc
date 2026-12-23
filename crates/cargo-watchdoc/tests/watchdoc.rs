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
        let mut process = Command::new(env!("CARGO_BIN_EXE_cargo-watchdoc"))
            .arg("watchdoc")
            .args(args)
            .current_dir(directory)
            // CI asks for colors, whose codes would hide how a line starts.
            .env("CARGO_TERM_COLOR", "never")
            .stderr(Stdio::piped())
            .spawn()?;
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

#[test]
fn an_edit_shows_up_in_the_served_docs() -> eyre::Result<()> {
    let project = tempfile::tempdir()?;
    write_library(project.path(), MANIFEST, "Before the edit.")?;
    let watchdoc = Watchdoc::start(project.path(), &[])?;
    let address = watchdoc.wait_for("Serving docs at:")?;
    let docs = watchdoc.wait_for_docs()?;
    assert_that!(docs, eq(&format!("{address}/demo_lib/")));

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

    write_docs(project.path(), "After the edit.")?;
    // The first build creates `Cargo.lock`, so another one may finish before the one for the edit.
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
fn an_edit_of_a_path_dependency_shows_up_in_the_served_docs() -> eyre::Result<()> {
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

    let watchdoc = Watchdoc::start(&app, &[])?;
    let address = watchdoc.wait_for("Serving docs at:")?;
    watchdoc.wait_for_docs()?;
    let docs = format!("{address}/shared/");
    assert_that!(get(&docs)?, contains_substring("Before the edit."));

    write_docs(&shared, "After the edit.")?;
    // The first build creates `Cargo.lock`, so another one may finish before the one for the edit.
    while !get(&docs)?.contains("After the edit.") {
        watchdoc.wait_for_docs()?;
    }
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
