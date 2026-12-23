# Repository guidelines

Conventions for `cargo-watchdoc`.
They apply on top of the personal agent guidelines (`~/CLAUDE.md` / `~/.codex/AGENTS.md`); where
this file is silent, those still hold.

## Layout

The workspace has one crate, `crates/cargo-watchdoc`, a binary that runs as `cargo watchdoc`.
It rebuilds the docs with `cargo doc` whenever a file in the workspace or one of its path
dependencies changes, serves them on localhost and reloads the open page after each successful build.

## Task runner

The repo drives everything through [Task](https://taskfile.dev) (`taskfile.yaml`).
Run a `task …` command exactly as written; do not substitute a hand-rolled `cargo …` equivalent.

| Task                    | Purpose                                                    |
| ----------------------- | ---------------------------------------------------------- |
| `task run`              | run `cargo watchdoc` on this workspace                     |
| `task format`           | format the workspace                                       |
| `task check`            | fast type-check on the host                                |
| `task test:fc`          | run the tests for every feature combination (the CI gate)  |
| `task lint:fc`          | clippy on every target and feature combination (the gate)  |
| `task lint:ast`         | ast-grep rules, which every lint task also runs            |
| `task cooldown:check`   | fail on a dependency younger than the cooldown (CI gate)   |
| `task typos`            | spellcheck                                                 |
| `task audit`            | security advisories                                        |
| `task unused`           | unused dependencies                                        |
| `task outdated`         | dependency updates, respecting the cooldown window         |
| `task build:goreleaser` | cross-build every release target in the zigbuild container |

The crate has no library target, so there are no doctests.

## Errors and lints

- Errors are `color_eyre` reports; the crate is a binary.
- `unwrap`, `expect`, `panic!` and indexing are denied outside tests.
- Fix clippy and ast-grep findings rather than silencing them; an `#[allow]` must carry a `reason`.

## Releases

- The crate is not published to crates.io, whose `cargo-watchdoc` name belongs to the upstream
  project; releases ship binaries and a Homebrew cask.
- The user-facing surface is the `cargo watchdoc` command line and the address it serves; a patch
  release keeps both working.
- A pull request with a change users notice adds one bullet under `## Unreleased` in
  `CHANGELOG.md`, and a breaking change leads with `**Breaking:**`.
  CI, tooling, tests, refactors and dependency bumps get no entry.
