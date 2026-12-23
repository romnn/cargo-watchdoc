//! Serves the `cargo doc` output on localhost, and rebuilds and reloads it whenever the workspace
//! or one of its path dependencies changes.

use clap::Parser;
use color_eyre::eyre;
use std::io::IsTerminal as _;
use std::net::Ipv4Addr;
use std::process::ExitCode;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::Notify;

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
    if let Some(browser) = cargo_config2::Config::load()?.doc.browser {
        std::process::Command::new(&browser.path)
            .args(&browser.args)
            .arg(url)
            .spawn()?;
    } else {
        opener::open_browser(url)?;
    }
    Ok(())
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
    let metadata = cargo_doc::metadata(&options.cargo_doc_args)?;
    let listener = bind().await?;
    let address = format!("http://{}", listener.local_addr()?);
    eprintln!("Serving docs at: {address}");

    // Holds at most one notification, so the changes during a build lead to one more build.
    let changed = Arc::new(Notify::new());
    let watcher = watch::watcher(&metadata, Arc::clone(&changed)).await?;
    let (publish, docs) = tokio::sync::watch::channel(None);

    let builds = async {
        let mut open_browser = options.open.is_some();
        loop {
            let open = options.open.as_ref().and_then(Option::as_deref);
            let docs = cargo_doc::build(&options.cargo_doc_args, &metadata, open).await?;
            if let Some(docs) = docs {
                let url = format!("{address}/{}/", docs.landing_crate);
                publish.send_replace(Some(docs));
                eprintln!("docs are up to date at {url}");
                if open_browser {
                    open_browser = false;
                    if let Err(err) = open_in_browser(&url) {
                        eprintln!("warning: failed to open a browser: {err:#}");
                    }
                }
            }

            changed.notified().await;
            if options.clear && std::io::stderr().is_terminal() {
                // Clears the screen and the scrollback, and moves to the top left.
                eprint!("\x1b[2J\x1b[3J\x1b[H");
            }
            eprintln!("files changed, building the docs again");
        }
    };

    tokio::select! {
        result = watcher.main() => Ok(result??),
        result = builds => result,
        result = axum::serve(listener, serve::router(docs, options.theme)) => Ok(result?),
    }
}
