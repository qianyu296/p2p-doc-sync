"""Exercise the exact desktop resumable transport against a real isolated archive.
Usage: python3 upload_resume_client_smoke.py /path/archive-server /path/resume-client-lab
"""
import contextlib
import hashlib
import json
import os
import pathlib
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request


def run(server, client):
    with tempfile.TemporaryDirectory(prefix="p2p-desktop-resume-") as tmp:
        base = pathlib.Path(tmp)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        url = f"http://127.0.0.1:{port}"
        token = secrets.token_hex(32)
        archive = base / "archive"
        env = dict(os.environ, ARCHIVE_LISTEN_ADDR=f"127.0.0.1:{port}",
                   ARCHIVE_STORAGE_DIR=str(archive), ARCHIVE_STATE_DIR=str(base / "state"),
                   ARCHIVE_AUTH_TOKEN=token, ARCHIVE_AUTO_CLEANUP="false")

        def request(path, body=None, digest=None, method=None):
            headers = {"Authorization": "Bearer " + token}
            if isinstance(body, dict):
                headers["Content-Type"] = "application/json"
                body = json.dumps(body).encode()
            if digest:
                headers["X-P2P-SHA256"] = digest
            with urllib.request.urlopen(urllib.request.Request(url + path, data=body, headers=headers, method=method), timeout=10) as response:
                return json.loads(response.read())

        @contextlib.contextmanager
        def running():
            with open(base / "server.log", "ab") as log:
                proc = subprocess.Popen([server],env=env,cwd=base,stdout=log,stderr=log)
                try:
                    for _ in range(80):
                        try:
                            if request("/api/health") == {"status": "ok"}:
                                break
                        except OSError:
                            time.sleep(.1)
                        if proc.poll() is not None:
                            raise RuntimeError("archive server exited early")
                    else:
                        raise RuntimeError("archive server unavailable")
                    yield proc
                finally:
                    if proc.poll() is None:
                        proc.kill()
                    proc.wait(timeout=5)

        payload = bytes(range(256)) * (6 * 1024 * 1024 // 256)
        source = base / "client-source.bin"
        source.write_bytes(payload)
        digest = hashlib.sha256(payload).hexdigest()
        offset = 4 * 1024 * 1024
        with running():
            req = request("/api/files/upload-resume/start",
                          {"path": "folder/document.bin", "size_bytes": len(payload), "sha256": digest})
            progress = request(f"/api/files/upload-resume/chunk/{req['id']}?offset=0",
                               payload[:offset], hashlib.sha256(payload[:offset]).hexdigest())
            assert progress["offset"] == offset
            assert not (archive / "folder/document.bin").exists()
        with running():
            # Same exact Rust module as the Windows worker, started in a new
            # process after the server restart; no shared in-memory state.
            result = subprocess.run([client, url, token, str(source), "folder/document.bin"],
                                    capture_output=True, text=True, timeout=60)
            assert result.returncode == 0, "desktop resumable helper failed"
            assert f"resumed_bytes={offset}" in result.stdout, result.stdout
            assert (archive / "folder/document.bin").read_bytes() == payload
            assert request("/api/quota")["used_bytes"] == len(payload)
            # Simulate a lost completion receipt and the Windows queue retry.
            duplicate=subprocess.run([client, url, token, str(source), "folder/document.bin"],
                                     capture_output=True, text=True, timeout=60)
            assert duplicate.returncode == 0
            assert "already_committed" in duplicate.stdout and f"resumed_bytes={len(payload)}" in duplicate.stdout,duplicate.stdout
            assert (archive / "folder/document.bin").read_bytes() == payload

            # Explicit conflict-copy uses the exact same guarded module with
            # no baseline at a different, deterministic name. An occupied
            # name with different bytes must never be overwritten.
            copy_path="folder/document (冲突副本-0123456789abcdef).bin"
            copy_source=base/"conflict-source.bin"
            copy_source.write_bytes(b"local conflicting revision")
            created=subprocess.run([client,url,token,str(copy_source),copy_path],capture_output=True,text=True,timeout=30)
            assert created.returncode==0,created.stderr
            same=subprocess.run([client,url,token,str(copy_source),copy_path],capture_output=True,text=True,timeout=30)
            assert same.returncode==0 and "already_committed" in same.stdout
            copy_source.write_bytes(b"different content")
            refused=subprocess.run([client,url,token,str(copy_source),copy_path],capture_output=True,text=True,timeout=30)
            assert refused.returncode!=0
            assert (archive/copy_path).read_bytes()==b"local conflicting revision"
            assert (archive/"folder/document.bin").read_bytes()==payload
            # Exact Windows transport sends a stricter version precondition
            # only for the administrator-approved replacement.
            preview=request("/api/admin/conflict-preview",{"path":copy_path})
            desired=copy_source.read_bytes()
            desired_hash=hashlib.sha256(desired).hexdigest()
            old_stage=request("/api/files/upload-resume/start",{
                "path":copy_path,"size_bytes":len(desired),"sha256":desired_hash,
                "guarded":True,"base_sha256":preview["sha256"]})
            request(f"/api/files/upload-resume/chunk/{old_stage['id']}?offset=0",
                    desired[:4],hashlib.sha256(desired[:4]).hexdigest())
            remote_edit=b"new remote bytes"
            request("/api/files/upload?"+urllib.parse.urlencode({"path":copy_path}),
                    remote_edit,hashlib.sha256(remote_edit).hexdigest())
            preview=request("/api/admin/conflict-preview",{"path":copy_path})
            implicit=subprocess.run([client,url,token,str(copy_source),copy_path,preview["sha256"]],
                                    capture_output=True,text=True,timeout=30)
            assert implicit.returncode!=0
            assert (archive/copy_path).read_bytes()==remote_edit
            args=[client,url,token,str(copy_source),copy_path,preview["sha256"],preview["version"]]
            explicit=subprocess.run(args,capture_output=True,text=True,timeout=30)
            assert explicit.returncode==0,explicit.stderr
            assert "resumed_bytes=0" in explicit.stdout,explicit.stdout
            assert not (base/"state"/"upload-resume"/(old_stage["id"]+".part")).exists()
            assert (archive/copy_path).read_bytes()==b"different content"
            stale=subprocess.run(args,capture_output=True,text=True,timeout=30)
            assert stale.returncode!=0
            assert (archive/copy_path).read_bytes()==b"different content"
            assert (archive/"folder/document.bin").read_bytes()==payload

            # Explicit absence uses its own wire guard; omitting the
            # baseline on an ordinary create must not silently rebind an
            # interrupted upload after a remote deletion.
            absent_path="folder/deleted-preview.bin"
            original=b"remote before deletion"
            raw_path="/api/files/upload?"+urllib.parse.urlencode({"path":absent_path})
            request(raw_path,original,hashlib.sha256(original).hexdigest())
            absent_stage=request("/api/files/upload-resume/start",{
                "path":absent_path,"size_bytes":len(desired),"sha256":desired_hash,
                "guarded":True,"base_sha256":hashlib.sha256(original).hexdigest()})
            request(f"/api/files/upload-resume/chunk/{absent_stage['id']}?offset=0",
                    desired[:4],hashlib.sha256(desired[:4]).hexdigest())
            request("/api/files/"+urllib.parse.quote(absent_path,safe="/"),method="DELETE")
            assert request("/api/admin/conflict-preview",{"path":absent_path})=={"state":"absent"}
            implicit=subprocess.run([client,url,token,str(copy_source),absent_path],
                                    capture_output=True,text=True,timeout=30)
            assert implicit.returncode!=0 and not (archive/absent_path).exists()
            explicit=subprocess.run([client,url,token,str(copy_source),absent_path,"--expect-absent"],
                                    capture_output=True,text=True,timeout=30)
            assert explicit.returncode==0,explicit.stderr
            assert "resumed_bytes=0" in explicit.stdout,explicit.stdout
            assert (archive/absent_path).read_bytes()==desired
            assert not (base/"state"/"upload-resume"/(absent_stage["id"]+".part")).exists()
            print("PASS exact desktop transport fences stale sessions after remote edit and explicitly confirmed absence")
        print("PASS exact desktop upload helper resumed at 4194304 bytes after server restart; 6 MiB full SHA-256 verified; duplicate retry did not reupload")
        print("PASS guarded conflict copy leaves original and existing copy intact; repeated copy idempotent; explicit snapshot overwrite succeeds only with fresh preview")


if __name__ == "__main__":
    run(str(pathlib.Path(sys.argv[1]).resolve()), str(pathlib.Path(sys.argv[2]).resolve()))

