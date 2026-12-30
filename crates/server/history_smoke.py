"""Isolated real HTTP history safety, private receipts, kill/restart and failure."""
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
import urllib.error
import urllib.request

def verify(executable):
    with tempfile.TemporaryDirectory(prefix="p2p-history-") as tmp:
        root = pathlib.Path(tmp)
        archive, state = root / "archive", root / "state"
        token = secrets.token_hex(32)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        url = f"http://127.0.0.1:{port}"
        env = dict(os.environ, ARCHIVE_LISTEN_ADDR=f"127.0.0.1:{port}",
                   ARCHIVE_STORAGE_DIR=str(archive), ARCHIVE_STATE_DIR=str(state),
                   ARCHIVE_AUTH_TOKEN=token, ARCHIVE_AUTO_CLEANUP="false", ARCHIVE_HISTORY_BYTES="12")
        def request(method, path, body=None, auth=token):
            headers = {"Authorization": "Bearer " + auth} if auth else {}
            if isinstance(body, bytes):
                headers["X-P2P-SHA256"] = hashlib.sha256(body).hexdigest()
            if isinstance(body, dict):
                headers["Content-Type"] = "application/json"
                body = json.dumps(body).encode()
            req = urllib.request.Request(url+path, data=body, headers=headers, method=method)
            try:
                with urllib.request.urlopen(req, timeout=10) as r:
                    return r.status, r.read()
            except urllib.error.HTTPError as e:
                return e.code, e.read()
        @contextlib.contextmanager
        def running():
            with open(root / "server.log", "ab") as log:
                p = subprocess.Popen([executable], cwd=root, env=env, stdout=log, stderr=log)
                try:
                    for _ in range(80):
                        try:
                            if request("GET", "/api/health")[0] == 200: break
                        except OSError: pass
                        if p.poll() is not None: raise RuntimeError("server failed")
                        time.sleep(.1)
                    else: raise RuntimeError("server not ready")
                    yield
                finally:
                    p.kill()
                    p.wait(timeout=5)
        def upload(path, bytes_):
            return request("POST", "/api/files/upload?path="+path, bytes_)[0]
        def resume_replace(path, old, new):
            code, body = request("POST","/api/files/upload-resume/start", {
                "path":path, "size_bytes":len(new), "sha256":hashlib.sha256(new).hexdigest(),
                "guarded":True,"base_sha256":hashlib.sha256(old).hexdigest()
            })
            assert code == 200, (code,body)
            i = json.loads(body)["id"]
            assert request("POST",f"/api/files/upload-resume/chunk/{i}?offset=0",new)[0] == 200
            return request("POST",f"/api/files/upload-resume/finish/{i}",b"")[0]
        def versions():
            history = state / "archive-history"
            result = []
            for d in history.iterdir():
                v = json.loads((d/"version.json").read_bytes())
                b = (d/"content").read_bytes()
                assert v["sha256"] == hashlib.sha256(b).hexdigest()
                assert v["size_bytes"] == len(b)
                result.append((v,b,d))
            return result
        with running():
            assert upload("doc.txt",b"aaaa") == 200
            assert upload("doc.txt",b"bbbb") == 200
            assert resume_replace("doc.txt",b"bbbb",b"cccc") == 200
            assert request("DELETE","/api/files/doc.txt")[0] == 200
            items = versions()
            assert sorted((m["reason"],b) for m,b,_ in items) == [("delete",b"cccc"),("replace",b"aaaa"),("replace",b"bbbb")]
            assert request("GET","/api/files/download/doc.txt")[0] == 404
            assert all(request("GET",f"/api/files/download/{d.name}/content")[0] == 404 for _,_,d in items)
            assert json.loads(request("GET","/api/files")[1]) == []
            assert upload("other.txt",b"dddd") == 200
            assert upload("other.txt",b"eeee") == 507
            assert resume_replace("other.txt",b"dddd",b"ffff") == 507
            assert request("DELETE","/api/files/other.txt")[0] == 507
            assert request("GET","/api/files/download/other.txt")[1] == b"dddd"
            print("PASS ordinary/resumable replacement and delete preserved complete hidden history; full history rejected changes")
        with running():
            assert len(versions()) == 3
            assert request("DELETE","/api/files/other.txt")[0] == 507
            assert request("GET","/api/files/download/other.txt")[1] == b"dddd"
            print("PASS history persisted after process kill; capacity and original bytes preserved")
if __name__ == "__main__":
    verify(str(pathlib.Path(sys.argv[1]).resolve()))
