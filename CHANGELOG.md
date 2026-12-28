# Changelog

## Unreleased

## v0.3.12

- **The docs of your crates stay while they are built again and when a build fails.** Cargo deletes
  them before it writes them again, so those of the last successful build are kept in memory.
- **An open page shows when the last build failed,** so its docs are older than the sources.
- **Build scripts that run cargo work.** The target directory is passed to `cargo doc` as an option,
  not as a variable that such a script inherits.
- **The ignore rules of the repository apply wherever in it the workspace is.** Its `.gitignore`
  files, `.git/info/exclude` and `core.excludesFile` count for a workspace or path dependency in a
  subdirectory too.
- **On Linux, ignored directories are not watched.** They no longer count towards the inotify limit,
  and a directory that cannot be watched costs only itself.
- **Changes to the project apply without a restart,** such as a new path dependency or ignore rule.
- **Ctrl-C leaves the browser open that `--open` started.**

## v0.3.11

- **The Linux binaries are static musl builds.** They no longer need a compatible glibc on the
  system.
- **The docs no longer rebuild on their own.** Builds started each other endlessly when `target/`
  was not gitignored, and git commands such as a commit started one.
- **It serves the docs cargo wrote, and opens them once they are built.** The address works for
  renamed libraries, `-- -p my-crate` and custom target directories, `--theme` and `--clear` take
  effect, a revisited page is no longer an old copy, and more than five tabs can stay open.
- **`--help`, `--version` and errors describe `cargo watchdoc`** as it is run.
- **An edit to a path dependency outside the workspace rebuilds the docs.**

## v0.3.10

- **The Homebrew cask supports Linux** as well as macOS.

## v0.3.9

- **Homebrew installs a cask instead of a formula:** `brew install --cask romnn/tap/cargo-watchdoc`.
- **There are binaries for Windows on ARM.**

## v0.3.7

- **The checksums file is named `checksums.txt` again.**

## v0.3.6

- **The address follows the package given with `-- -p`,** and is printed after every rebuild.
- **Unknown addresses lead to the docs** instead of a 404 page.

## v0.3.5

- **`cargo watchdoc --version` prints the version.**

## v0.3.4

- **First release of this fork,** with binaries for Linux, macOS and Windows and a Homebrew formula.
