"""Reproducible isolated HTTP large-file/drop/restart lab (no real user data).
Run with archive-server and the exact desktop transport lab executable.
Simulated inter-chunk stalls and broken HTTP connection, NOT real mobile NAT.
"""
import contextlib
import hashlib
import http.client
import json
import os
import pathlib
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request

MIB = 1024 * 1024
CHUNK = 4 * MIB
SIZE = 256 * MIB
FIRST = 128 * MIB
DOWNLOAD_PREFIX = 64 * MIB


def run(server: str, client: str) -> None:
    with tempfile.TemporaryDirectory(prefix="p2p-large-resume-") as tmp:
        root = pathlib.Path(tmp)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        url = f"http://127.0.0.1:{port}"
        token = secrets.token_hex(32)
        archive = root / "archive"
        state = root / "state"
        env = dict(os.environ, ARCHIVE_LISTEN_ADDR=f"127.0.0.1:{port}",
                   ARCHIVE_STORAGE_DIR=str(archive), ARCHIVE_STATE_DIR=str(state),
                   ARCHIVE_AUTH_TOKEN=token, ARCHIVE_AUTO_CLEANUP="false")

        @contextlib.contextmanager
        def running():
            with open(root / "server.log", "ab") as log:
                proc = subprocess.Popen([server], cwd=root, env=env, stdout=log, stderr=log)
                try:
                    for _ in range(80):
                        try:
                            with urllib.request.urlopen(url + "/api/health", timeout=2) as response:
                                if response.status == 200:
                                    break
                        except OSError:
                            time.sleep(.1)
                    else:
                        raise RuntimeError("server unavailable")
                    yield
                finally:
                    if proc.poll() is None:
                        proc.kill()
                    proc.wait(timeout=5)

        def request(path, data=None, headers=None):
            h = {"Authorization": "Bearer " + token, **(headers or {})}
            if isinstance(data, dict):
                h["Content-Type"] = "application/json"
                data = json.dumps(data).encode()
            return urllib.request.urlopen(urllib.request.Request(url + path, data=data, headers=h), timeout=60)

        source = root / "large.bin"
        digest = hashlib.sha256()
        # Deterministic 1 MiB chunks, no giant in-memory buffer.
        with source.open("wb") as f:
            for i in range(SIZE // MIB):
                data = bytes((b + i) % 256 for b in range(256)) * (MIB // 256)
                f.write(data)
                digest.update(data)
        expected = digest.hexdigest()
        start_body = {"path": "large.bin", "size_bytes": SIZE, "sha256": expected,
                      "guarded": True, "base_sha256": None}
        upload_started = time.monotonic()
        with running():
            with request("/api/files/upload-resume/start", start_body) as r:
                session = json.load(r)
            upload_id = session["id"]
            offset = 0
            with source.open("rb") as f:
                while offset < FIRST:
                    data = f.read(CHUNK)
                    # Artificial latency between verified blocks.
                    time.sleep(.05)
                    with request(f"/api/files/upload-resume/chunk/{upload_id}?offset={offset}", data,
                                 {"X-P2P-SHA256": hashlib.sha256(data).hexdigest()}) as r:
                        reply = json.load(r)
                    offset += len(data)
                    assert reply["offset"] == offset
                assert offset == FIRST
                next_chunk = f.read(CHUNK)
            # Send only half a megabyte of a declared 4 MiB block at a paced
            # rate and close the actual HTTP connection. It cannot be committed.
            sock = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            sock.putrequest("POST", f"/api/files/upload-resume/chunk/{upload_id}?offset={FIRST}")
            sock.putheader("Authorization", "Bearer " + token)
            sock.putheader("Content-Length", str(CHUNK))
            sock.putheader("X-P2P-SHA256", hashlib.sha256(next_chunk).hexdigest())
            sock.endheaders()
            for i in range(4):
                sock.send(next_chunk[i * MIB // 8:(i + 1) * MIB // 8])
                time.sleep(.08)
            sock.close()
            time.sleep(.3)
            with request("/api/files/upload-resume/start", start_body) as r:
                progress = json.load(r)
                assert progress["offset"] == FIRST
            assert not (archive / "large.bin").exists()
        with running():
            # New server and new desktop transport process.
            completed = subprocess.run([client, url, token, str(source), "large.bin"], capture_output=True,
                                       text=True, timeout=180)
            assert completed.returncode == 0, "desktop helper failed"
            assert f"resumed_bytes={FIRST}" in completed.stdout
            upload_s = time.monotonic() - upload_started
            assert (archive / "large.bin").stat().st_size == SIZE
            with (archive / "large.bin").open("rb") as f:
                actual = hashlib.file_digest(f, "sha256").hexdigest()
            assert actual == expected
            recv_hash = hashlib.sha256()
            download_started = time.monotonic()
            with request("/api/files/download-verified/large.bin") as r:
                version = r.headers["X-P2P-Version"]
                remaining = DOWNLOAD_PREFIX
                while remaining:
                    chunk = r.read(min(remaining, MIB))
                    assert chunk
                    recv_hash.update(chunk)
                    remaining -= len(chunk)
                # Deliberate end of connection while downloading the file body.
            with request("/api/files/download-verified/large.bin", headers={
                "X-P2P-Resume-Offset": str(DOWNLOAD_PREFIX),
                "X-P2P-Resume-Version": version,
            }) as r:
                assert int(r.headers["X-P2P-File-Offset"]) == DOWNLOAD_PREFIX
                assert int(r.headers["Content-Length"]) == SIZE - DOWNLOAD_PREFIX + 32
                remaining = SIZE - DOWNLOAD_PREFIX
                while remaining:
                    chunk = r.read(min(remaining, MIB))
                    assert chunk
                    recv_hash.update(chunk)
                    remaining -= len(chunk)
                trailer = r.read(32)
                assert trailer == recv_hash.digest()
                assert r.read(1) == b""
            assert recv_hash.hexdigest() == expected
            download_s = time.monotonic() - download_started
        print("LAB_METRICS " + json.dumps({
            "scope": "isolated localhost HTTP, artificial block delays and actual connection/process interruption",
            "file_bytes": SIZE, "upload_persisted_before_restart": FIRST,
            "discarded_incomplete_block_bytes_sent": MIB // 2,
            "upload_suffix_bytes": SIZE - FIRST,
            "download_prefix_bytes": DOWNLOAD_PREFIX,
            "download_suffix_bytes": SIZE - DOWNLOAD_PREFIX,
            "full_sha256_matched": True,
            "upload_elapsed_seconds_including_stalls_restart_and_hash": round(upload_s, 3),
            "download_elapsed_seconds": round(download_s, 3),
        }))
        print("PASS 256 MiB guarded upload and verified archive download resumed without retransmitting saved bytes")


if __name__ == "__main__":
    run(str(pathlib.Path(sys.argv[1]).resolve()), str(pathlib.Path(sys.argv[2]).resolve()))
