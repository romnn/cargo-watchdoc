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

A CLI to generate and serve your `cargo doc` documentation with hot-reloading during development.

### Installation

Pick one:

```bash
# With Homebrew
brew install --cask romnn/tap/cargo-watchdoc

# From source, which compiles it and takes a few minutes
cargo install --locked --git https://github.com/romnn/cargo-watchdoc.git cargo-watchdoc
```

### Usage

Simply run `cargo watchdoc` in your project.

#### Acknowledgement

This is an updated fork of [`ModProg/cargo-watchdoc`](https://github.com/ModProg/cargo-watchdoc).
