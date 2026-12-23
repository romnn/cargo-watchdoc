# Changelog

## Unreleased

- **The Linux binaries are static musl builds.** They no longer need a compatible glibc on the
  system.
- **The docs no longer rebuild on their own.** Builds started each other endlessly when `target/`
  was not gitignored, and git commands such as a commit started one.
- **The address is the one cargo wrote the docs to.** It was a page that does not exist for a
  renamed library, `-- -p` with a hyphen or after other flags, and a configured target.
- **`--open` waits for the docs.** The browser no longer reloads endlessly until the first build
  succeeds, and the docs are still served when no browser can be started.
- **`--theme` and `--clear` work.** Both were accepted and ignored.
- **More than five tabs can be open.** An open page no longer keeps a connection to the server.
- **Browsers no longer show their own copy of a page from before a build.**
- **Ctrl-C and new edits take effect during a build,** and large builds no longer print "sending
  into a full channel".
- **`-- --manifest-path`, `--config`, `--locked`, `--offline` and `--target-dir` apply to the whole
  command,** not only to `cargo doc`.
