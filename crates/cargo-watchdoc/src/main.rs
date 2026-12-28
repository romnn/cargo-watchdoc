//! Serves the `cargo doc` output on localhost, and rebuilds and reloads it whenever the workspace
//! or one of its path dependencies changes.

use clap::Parser;
use color_eyre::eyre;
use std::io::IsTerminal as _;
use std::net::Ipv4Addr;
use std::process::{ExitCode, Stdio};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::process::Command;

mod cargo_doc;
mod serve;
mod watch;

// musl's own allocator serializes allocations across threads.
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The arguments as cargo passes them on, which begin with the subcommand's name.
#[derive(Parser, Debug)]
#[command(name = "cargo", bin_name = "cargo")]
enum Cargo {
    Watchdoc(Options),
}

/// Serve the docs of a Rust project, and rebuild them whenever a file changes
#[derive(clap::Args, Debug)]
#[command(version)]
struct Options {
    /// Open the docs in the browser, of PACKAGE if given
    #[arg(short, long, value_name = "PACKAGE")]
    #[expect(
        clippy::option_option,
        reason = "clap's type for an option whose value is optional"
    )]
    open: Option<Option<String>>,

    /// Clear the terminal before every rebuild
    #[arg(short, long)]
    clear: bool,

    /// Show the docs in this theme, whatever rustdoc's settings say
    #[arg(short, long)]
    theme: Option<serve::Theme>,

    /// Arguments for `cargo doc`, such as `--no-deps` or `-p my-crate`
    #[arg(allow_hyphen_values = true, last = true)]
    cargo_doc_args: Vec<String>,
}

/// Binds the usual port, or any other if that one is not available.
async fn bind() -> std::io::Result<TcpListener> {
    match TcpListener::bind((Ipv4Addr::LOCALHOST, 4153)).await {
        Ok(listener) => Ok(listener),
        Err(_) => TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await,
    }
}

/// Opens `url` in the browser that `cargo doc --open` would use.
fn open_in_browser(url: &str) -> eyre::Result<()> {
    let mut browser = if let Some(browser) = cargo_config2::Config::load()?.doc.browser {
        let mut command = Command::new(&browser.path);
        command.args(&browser.args);
        command
    } else if let Some(browser) = std::env::var_os("BROWSER") {
        Command::new(browser)
    } else {
        return Ok(open::that_detached(url)?);
    };
    browser
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // The terminal interrupts the process group of this program, which the browser outlives in one
    // of its own.
    #[cfg(unix)]
    browser.process_group(0);
    browser.spawn()?;
    Ok(())
}

cfg_select! {
    unix => {
        /// Waits until the user or the system asks the program to quit.
        ///
        /// Quitting in order stops a running `cargo doc`.
        async fn quit_signal() -> std::io::Result<()> {
            use tokio::signal::unix::{SignalKind, signal};
            let mut interrupt = signal(SignalKind::interrupt())?;
            let mut terminate = signal(SignalKind::terminate())?;
            let mut hangup = signal(SignalKind::hangup())?;
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
                _ = hangup.recv() => {}
            }
            Ok(())
        }
    }
    _ => {
        use tokio::signal::ctrl_c as quit_signal;
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let Cargo::Watchdoc(options) = Cargo::parse();
    match run(options).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {}", format!("{err:#}").trim_end());
            ExitCode::FAILURE
        }
    }
}

async fn run(options: Options) -> eyre::Result<()> {
    let mut metadata = cargo_doc::metadata(&options.cargo_doc_args).await?;
    let listener = bind().await?;
    let address = format!("http://{}", listener.local_addr()?);
    eprintln!("Serving docs at: {address}");

    let mut watcher = watch::Watcher::new(&metadata).await?;
    let (publish, status) = tokio::sync::watch::channel(serve::Status::default());

    let builds = async {
        let mut open_browser = options.open.is_some();
        // Whether the project can differ from what `metadata` and the watcher know.
        let mut is_project_outdated = false;
        loop {
            let open = options.open.as_ref().and_then(Option::as_deref);
            if let Some(docs) = cargo_doc::build(&options.cargo_doc_args, &metadata, open).await? {
                let url = format!("{address}/{}/", docs.landing_crate);
                publish.send_replace(serve::Status {
                    docs: Some(Arc::new(docs)),
                    has_failed: false,
                });
                eprintln!("docs are up to date at {url}");
                if open_browser {
                    open_browser = false;
                    if let Err(err) = open_in_browser(&url) {
                        eprintln!("warning: failed to open a browser: {err:#}");
                    }
                }
            } else {
                publish.send_modify(|status| status.has_failed = true);
            }

            let change = watcher.changed().await?;
            if options.clear && std::io::stderr().is_terminal() {
                // Clears the screen and the scrollback, and moves to the top left.
                eprint!("\x1b[2J\x1b[3J\x1b[H");
            }
            eprintln!("files changed, building the docs again");
            is_project_outdated |= change == watch::Change::Project;
            if is_project_outdated {
                // This fails for a crate that is only half there, for which `cargo doc` shows why.
                // The project then stays as it was, and the next change leads to another try.
                let update = async {
                    let current = cargo_doc::metadata(&options.cargo_doc_args).await?;
                    watcher.update(&current).await?;
                    metadata = current;
                    eyre::Ok(())
                };
                is_project_outdated = update.await.is_err();
            }
        }
    };

    tokio::select! {
        result = quit_signal() => Ok(result?),
        result = builds => result,
        result = axum::serve(listener, serve::router(status, options.theme)) => Ok(result?),
    }
}
