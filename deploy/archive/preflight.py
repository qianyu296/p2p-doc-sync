#!/usr/bin/env python3
"""Archive source deployment guardrails and unauthenticated endpoint smoke probe.

Never print the configured credential, private paths, or remote response bodies.
This supplements, not replaces, the server's own fail-closed validation.
"""
import argparse
import ipaddress
import json
import os
from pathlib import Path
import re
import ssl
import stat
import sys
import urllib.error
import urllib.parse
import urllib.request


class CheckError(ValueError):
    """User-actionable error safe to display in service logs."""


def validate_listen(value: str) -> None:
    match = re.fullmatch(r"(\[[0-9a-fA-F:]+\]|[0-9.]+):([0-9]{1,5})", value)
    if not match:
        raise CheckError("ARCHIVE_LISTEN_ADDR must be an IP loopback socket address.")
    try:
        address = ipaddress.ip_address(match.group(1).strip("[]"))
    except ValueError:
        raise CheckError("ARCHIVE_LISTEN_ADDR must be a valid IP loopback socket address.") from None
    if not address.is_loopback or not 1 <= int(match.group(2)) <= 65535:
        raise CheckError("Archive HTTP must remain on a nonzero loopback port; use local HTTPS reverse proxy.")


def private_path(env: dict, key: str) -> Path:
    value = env.get(key, "")
    path = Path(value)
    if not value or not path.is_absolute():
        raise CheckError(f"{key} must be an explicit absolute path.")
    try:
        resolved = path.resolve(strict=True)
        metadata = resolved.stat()
        if path != resolved:
            raise CheckError(f"{key} must be a canonical directory without symlink components.")
        if not stat.S_ISDIR(metadata.st_mode) or metadata.st_mode & 0o077:
            raise CheckError(f"{key} must be a private directory (mode 0700).")
        if hasattr(os, 'geteuid') and metadata.st_uid != os.geteuid():
            raise CheckError(f"{key} must be owned by the archive service account.")
        if not os.access(resolved, os.R_OK | os.W_OK | os.X_OK):
            raise CheckError(f"{key} must be readable and writable by the archive service account.")
        return resolved
    except (OSError, RuntimeError):
        raise CheckError(f"{key} must be an existing private directory.") from None


def validate_env(env: dict, source_root: Path) -> None:
    validate_listen(env.get("ARCHIVE_LISTEN_ADDR", "127.0.0.1:8080"))
    token = env.get("ARCHIVE_AUTH_TOKEN", "")
    # Same bounds, alphabet and symbol count as shared-core protocol validator.
    if not re.fullmatch(r"[A-Za-z0-9_-]{43,128}", token) or len(set(token)) < 12:
        raise CheckError("ARCHIVE_AUTH_TOKEN is missing or invalid; use 32 OS-random bytes, never the example placeholder.")
    data = private_path(env, "ARCHIVE_STORAGE_DIR")
    state = private_path(env, "ARCHIVE_STATE_DIR")
    if data == state or data in state.parents or state in data.parents:
        raise CheckError("Archive and private state must be separate, non-nested directories.")
    for path in (data, state):
        if path == source_root or source_root in path.parents or path in source_root.parents:
            raise CheckError("Archive and state must be separate from the checkout; never store private data in Git.")
    if "ARCHIVE_HISTORY_BYTES" in env:
        value = env["ARCHIVE_HISTORY_BYTES"]
        if not re.fullmatch(r"[0-9]{1,20}", value) or not 1 <= int(value) <= (2**64 - 1):
            raise CheckError("ARCHIVE_HISTORY_BYTES must be a positive 64-bit integer.")
    if env.get("ARCHIVE_AUTO_CLEANUP", "false").lower() not in {"0", "1", "false", "true"}:
        raise CheckError("ARCHIVE_AUTO_CLEANUP must be 0/1 or false/true.")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def origin(value: str) -> str:
    try:
        parsed = urllib.parse.urlsplit(value)
        if (parsed.scheme not in {"http", "https"} or not parsed.hostname or parsed.username is not None
                or parsed.password is not None or parsed.path not in {"", "/"} or parsed.query or parsed.fragment):
            raise ValueError
        if parsed.port == 0:
            raise ValueError
        if parsed.scheme == "http" and not ipaddress.ip_address(parsed.hostname).is_loopback:
            raise ValueError
    except ValueError:
        raise CheckError("Probe only an explicit HTTPS origin, or an HTTP loopback IP and port.") from None
    return value.rstrip("/")


def smoke(url: str) -> None:
    base = origin(url)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect(),
              urllib.request.HTTPSHandler(context=ssl.create_default_context()))
    try:
        with opener.open(base + "/api/health", timeout=10) as reply:
            if reply.status != 200 or json.loads(reply.read(4097)) != {"status": "ok"}:
                raise CheckError("Health endpoint did not return the expected response.")
        try:
            with opener.open(base + "/api/session", timeout=10):
                pass
        except urllib.error.HTTPError as exc:
            if exc.code == 401:
                return
        raise CheckError("Unauthenticated session must be rejected with HTTP 401.")
    except (urllib.error.URLError, OSError, ValueError) as exc:
        if isinstance(exc, CheckError):
            raise
        raise CheckError("Health probe failed; check HTTPS certificate, ingress, and loopback listener.") from None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    choice = parser.add_mutually_exclusive_group(required=True)
    choice.add_argument("--check-env", action="store_true")
    choice.add_argument("--probe", help="HTTPS origin or local HTTP loopback origin; never sends credentials")
    args = parser.parse_args()
    try:
        if args.check_env:
            validate_env(dict(os.environ), Path(__file__).resolve().parents[2])
            print("Archive source deployment preflight passed.")
        else:
            smoke(args.probe)
            print("Health probe passed and unauthenticated session rejected.")
        return 0
    except CheckError as exc:
        print(f"Archive preflight: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
