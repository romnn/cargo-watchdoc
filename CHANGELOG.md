# Changelog

## Unreleased

- **The Linux binaries are static musl builds.** They no longer need a compatible glibc on the
  system.
- **The docs no longer rebuild on their own.** Builds started each other endlessly when `target/`
  was not gitignored, and git commands such as a commit started one.
