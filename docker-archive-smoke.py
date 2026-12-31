#!/usr/bin/env python3
"""Actual Compose smoke in a disposable Linux Docker CI runner. Not for production."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import urllib.error
import urllib.request

def main():
    if os.geteuid() != 0 or os.environ.get("GITHUB_ACTIONS") != "true":
        raise SystemExit("Run only as root inside the disposable GitHub Actions runner.")
    with tempfile.TemporaryDirectory(prefix="archive-docker-ci-") as directory:
        root = Path(directory)
        for name in ("archive", "private-state"):
            path = root / name
            path.mkdir(mode=0o700)
            os.chown(path, 10001, 10001)
        token = secrets.token_hex(32)
        conf = root / "archive.env"
        conf.write_text("ARCHIVE_AUTH_TOKEN=" + token + "\nARCHIVE_AUTO_CLEANUP=false\n")
        conf.chmod(0o600)
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        env = dict(os.environ, ARCHIVE_DATA_ROOT=str(root), ARCHIVE_ENV_FILE=str(conf),
                   ARCHIVE_PORT=str(port), ARCHIVE_IMAGE="archive-ci:" + secrets.token_hex(8),
                   CARGO_BUILD_JOBS="2")
        project = "archive-ci-" + secrets.token_hex(6)
        compose = ["docker", "compose", "-p", project]
        base = "http://127.0.0.1:" + str(port)
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

        def run(*args, capture=False, check=True):
            return subprocess.run([*compose, *args], env=env, check=check,
                                  text=True, capture_output=capture)

        def req(method, path, auth=None, data=None):
            headers = {}
            if auth:
                headers["Authorization"] = "Bearer " + auth
            if isinstance(data, bytes):
                headers["X-P2P-SHA256"] = hashlib.sha256(data).hexdigest()
            elif isinstance(data, dict):
                data = json.dumps(data).encode()
                headers["Content-Type"] = "application/json"
            request = urllib.request.Request(base + path, method=method, headers=headers, data=data)
            try:
                with opener.open(request, timeout=10) as res:
                    return res.status, res.read()
            except urllib.error.HTTPError as err:
                return err.code, err.read()

        def up():
            run("up", "-d", "--no-build", "--pull", "never", "--wait", "--wait-timeout", "120")

        def container_id():
            return run("ps", "-q", "archive", capture=True).stdout.strip()

        def image_id(container):
            return subprocess.check_output(["docker", "inspect", "--format", "{{.Image}}", container], text=True).strip()

        try:
            run("config", "--quiet")
            run("build", "archive")
            # Fail closed before trying to bind an unsafe address.
            weak = run("run", "--rm", "--no-deps", "-e", "ARCHIVE_AUTH_TOKEN=weak",
                       "archive", capture=True, check=False)
            assert weak.returncode != 0 and "missing or invalid" in weak.stderr
            unsafe = run("run", "--rm", "--no-deps", "-e", "ARCHIVE_LISTEN_ADDR=0.0.0.0:8080",
                         "archive", capture=True, check=False)
            assert unsafe.returncode != 0 and "loopback" in unsafe.stderr
            print("PASS weak credential and non-loopback listener refused", flush=True)
            up()
            first = container_id()
            assert first
            image = image_id(first)
            policy = subprocess.check_output(["docker", "inspect", "--format",
                "{{.Config.User}} {{.HostConfig.ReadonlyRootfs}} {{.HostConfig.NetworkMode}} {{.HostConfig.Privileged}}",
                first], text=True).strip()
            assert policy == "10001:10001 true host false"
            assert req("GET", "/api/health")[0] == 200
            assert req("GET", "/api/session")[0] == 401
            assert json.loads(req("GET", "/api/session", token)[1])["admin"]
            code, body = req("POST", "/api/admin/devices", token,
                             {"label":"CI reader","permissions":{"read":True,"upload":False,"delete":False}})
            assert code == 201
            reader = json.loads(body)
            credential = reader["token"]
            first_bytes, latest = b"first test fixture", b"updated test fixture"
            assert req("POST", "/api/files/upload?path=ci.txt", token, first_bytes)[0] == 200
            assert req("POST", "/api/files/upload?path=ci.txt", token, latest)[0] == 200
            verified = latest + hashlib.sha256(latest).digest()
            assert req("GET", "/api/files/download-verified/ci.txt", credential) == (200, verified)
            assert req("POST", "/api/files/upload?path=denied.txt", credential, latest)[0] == 403
            assert not json.loads(req("GET", "/api/session", credential)[1])["admin"]
            print("PASS health, non-root policy, role isolation and verified upload/download", flush=True)

            run("restart", "archive")
            up()
            assert image_id(container_id()) == image
            assert req("GET", "/api/files/download-verified/ci.txt", credential) == (200, verified)

            # Simulate ordinary removal/redeployment (no build, no data reset).
            run("down")
            up()
            second = container_id()
            assert second != first and image_id(second) == image
            assert req("GET", "/api/session", credential)[0] == 200
            assert req("GET", "/api/files/download-verified/ci.txt", credential) == (200, verified)
            assert any((p / "content").read_bytes() == first_bytes for p in (root / "private-state" / "archive-history").iterdir())
            assert (root / "archive" / "ci.txt").read_bytes() == latest
            print("PASS restart and recreation reused image; archive, independent credential and history persisted", flush=True)
        finally:
            run("down", check=False)
            subprocess.run(["docker", "image", "rm", env["ARCHIVE_IMAGE"]], check=False)

if __name__ == "__main__":
    main()
