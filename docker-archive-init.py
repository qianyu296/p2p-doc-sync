#!/usr/bin/env python3
"""Explicit one-time initializer for the documented Linux Docker paths.

Never rewrites existing storage or credential files. No secret is printed.
"""
import os
from pathlib import Path
import secrets
import stat

ROOT = Path("/var/lib/p2p-doc-sync-docker")
CONFIG_DIR = Path("/etc/p2p-doc-sync")
CONFIG = CONFIG_DIR / "docker-archive.env"
UID = GID = 10001


def ensure_config_parent():
    try:
        CONFIG_DIR.mkdir(mode=0o700)
    except FileExistsError:
        pass
    meta = CONFIG_DIR.lstat()
    if not stat.S_ISDIR(meta.st_mode) or meta.st_uid != 0 or meta.st_mode & 0o077:
        raise SystemExit("Configuration directory must be private and root-owned; refusing to change it.")


def main():
    if os.geteuid() != 0:
        raise SystemExit("Run the reviewed initializer with sudo on the archive host.")
    os.umask(0o077)
    ensure_config_parent()
    if os.path.lexists(ROOT) or os.path.lexists(CONFIG):
        raise SystemExit("Archive data or config already exists. Do not reinitialize; use the existing configuration or the migration guide.")
    # Fresh parent and children, exclusive creation. Never follow or overwrite an existing path.
    ROOT.mkdir(mode=0o700)
    for name in ("archive", "private-state"):
        path = ROOT / name
        path.mkdir(mode=0o700)
        os.chown(path, UID, GID)
    with os.fdopen(os.open(CONFIG, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600), "w", encoding="utf-8") as f:
        f.write("ARCHIVE_AUTH_TOKEN=" + secrets.token_hex(32) + "\nARCHIVE_AUTO_CLEANUP=false\n")
        f.flush()
        os.fsync(f.fileno())
    for directory in (ROOT, CONFIG_DIR):
        fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
    print("Docker archive configuration initialized; no credential printed.")


if __name__ == "__main__":
    main()
