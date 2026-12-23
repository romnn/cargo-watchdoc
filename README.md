<h1 align="center">cargo-watchdoc</h1>

<p align="center">
    <a href="https://github.com/romnn/cargo-watchdoc/actions/workflows/build.yaml"
        ><img
            alt="build status"
            src="https://img.shields.io/github/actions/workflow/status/romnn/cargo-watchdoc/build.yaml?branch=main&label=build"
    /></a>
    <a href="https://github.com/romnn/cargo-watchdoc/actions/workflows/test.yaml"
        ><img
            alt="test status"
            src="https://img.shields.io/github/actions/workflow/status/romnn/cargo-watchdoc/test.yaml?branch=main&label=test"
    /></a>
    <a href="https://deps.rs/repo/github/romnn/cargo-watchdoc"
        ><img alt="dependency status" src="https://deps.rs/repo/github/romnn/cargo-watchdoc/status.svg"
    /></a>
</p>

Runs `cargo doc`, serves the docs on localhost, and rebuilds them and reloads the page whenever you
save a file.

## Install

Pick one:

```bash
# With Homebrew
brew install --cask romnn/tap/cargo-watchdoc

# From source, which compiles it and takes a few minutes
cargo install --locked --git https://github.com/romnn/cargo-watchdoc.git cargo-watchdoc
```

## Usage

Run it in your project, and open the docs in the browser once they are built:

```bash
cargo watchdoc --open
```

The address is `http://127.0.0.1:4153`, or another port when that one is taken.

```bash
# Open the docs of one crate, such as a dependency
cargo watchdoc --open serde

# Pass arguments to `cargo doc` after `--`
cargo watchdoc -- --no-deps --document-private-items

# Show the docs in the ayu theme, and clear the terminal before every rebuild
cargo watchdoc --theme ayu --clear
```

It watches the workspace, without build output and the files your `.gitignore` names. Edits to a path
dependency outside the workspace are not noticed.

## Acknowledgement

This is an updated fork of [`ModProg/cargo-watchdoc`](https://github.com/ModProg/cargo-watchdoc).

## License

MIT OR Apache-2.0
