#!/bin/sh
# Run the service compiled on this server from this exact checkout (never from Releases).
set -eu
umask 077
root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd -P)
command -v python3 >/dev/null 2>&1 || { echo 'Python 3 is required for archive deployment preflight.' >&2; exit 2; }
python3 "$root/deploy/archive/preflight.py" --check-env
binary="$root/target/release/archive-server"
if [ ! -f "$binary" ] || [ ! -x "$binary" ]; then
  echo 'Local archive binary missing; run sh deploy/archive/build-source.sh in this checkout first.' >&2
  exit 2
fi
# No cargo/git/network dependency fetch while holding the production credential.
exec "$binary"
