# Changelog

## Unreleased

- **The Linux binaries are static musl builds.** They no longer need a compatible glibc on the
  system.
- **The docs no longer rebuild on their own.** Builds started each other endlessly when `target/`
  was not gitignored, and git commands such as a commit started one.
- **It serves the docs cargo wrote, and opens them once they are built.** The address works for
  renamed libraries, `-- -p my-crate` and custom target directories, `--theme` and `--clear` take
  effect, a revisited page is no longer an old copy, and more than five tabs can stay open.
- **`--help`, `--version` and errors describe `cargo watchdoc`** as it is run.
- **An edit to a path dependency outside the workspace rebuilds the docs.**
