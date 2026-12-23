#!/usr/bin/env bash
# Runs goreleaser with the given arguments inside the cargo-zigbuild container that
# `task goreleaser` starts, after installing what the image lacks.
set -euo pipefail

# Hands the outputs back to the host user, but only where the container's root is the host's root,
# as `0` in the outer column of `uid_map` says.
# Under rootless Docker or Podman it already is the host user, and a chown would give the files to
# a sub-uid.
fix_perms() {
    local outer
    read -r _ outer _ </proc/self/uid_map
    if [ "$outer" != 0 ]; then
        return
    fi
    for dir in target goreleaser-dist; do
        if [ -e "$dir" ]; then
            chown -R "$HOST_UID:$HOST_GID" "$dir"
        fi
    done
}
trap fix_perms EXIT

case "$(uname -m)" in
x86_64) arch=x86_64 ;;
aarch64 | arm64) arch=arm64 ;;
*)
    echo "goreleaser.sh: unsupported architecture $(uname -m)" >&2
    exit 1
    ;;
esac

# The image's Rust lags stable; goreleaser adds the release targets itself.
rustup toolchain install stable --profile minimal --no-self-update
rustup default stable

# The image ships zig and cargo-zigbuild, but not goreleaser.
curl -sSfL "https://github.com/goreleaser/goreleaser/releases/download/v$GORELEASER_VERSION/goreleaser_Linux_$arch.tar.gz" |
    tar -xz -C /usr/local/bin goreleaser

# The bind-mounted repository belongs to another uid.
git config --global --add safe.directory "$PWD"

goreleaser "$@"
