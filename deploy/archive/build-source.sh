#!/bin/sh
# Build the archive service *locally* from the pinned checkout; no package download.
set -eu
umask 022
root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd -P)
if [ "${ARCHIVE_AUTH_TOKEN+x}" = x ]; then
  echo 'Refusing to build with a production credential in the environment; build before loading archive.env.' >&2
  exit 2
fi
command -v cargo >/dev/null 2>&1 || { echo 'Install Rust/Cargo for your platform before building.' >&2; exit 2; }
# Always use the checkout's target directory, not an inherited CARGO_TARGET_DIR.
# The lockfile is mandatory; rustc may fetch locked dependencies on first build.
cargo build --manifest-path "$root/Cargo.toml" --target-dir "$root/target" --locked --release -p archive-server
