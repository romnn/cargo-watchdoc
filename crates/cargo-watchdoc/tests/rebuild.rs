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
    fn start(project: &Path) -> eyre::Result<Self> {
        let mut process = Command::new(env!("CARGO_BIN_EXE_cargo-watchdoc"))
            .arg("watchdoc")
            .current_dir(project)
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
    let (host, path) = address.split_once('/').ok_or_eyre("no path")?;
    let mut stream = TcpStream::connect(host)?;
    write!(stream, "GET /{path} HTTP/1.0\r\n\r\n")?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

#[test]
fn an_edit_shows_up_in_the_served_docs() -> eyre::Result<()> {
    let project = tempfile::tempdir()?;
    let source = project.path().join("src/lib.rs");
    std::fs::create_dir(project.path().join("src"))?;
    std::fs::write(
        project.path().join("Cargo.toml"),
        indoc! {r#"
            [package]
            name = "demo-lib"
            edition = "2024"
        "#},
    )?;
    std::fs::write(&source, "//! Before the edit.")?;

    let watchdoc = Watchdoc::start(project.path())?;
    let address = watchdoc.wait_for("Serving docs at:")?;
    watchdoc.wait_for("reloading docs")?;
    assert_that!(
        get(&format!("{address}/"))?,
        contains_substring("Before the edit.")
    );

    std::fs::write(&source, "//! After the edit.")?;
    watchdoc.wait_for("reloading docs")?;
    assert_that!(
        get(&format!("{address}/"))?,
        contains_substring("After the edit.")
    );
    Ok(())
}
