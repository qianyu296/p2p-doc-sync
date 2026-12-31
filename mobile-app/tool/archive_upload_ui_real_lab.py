#!/usr/bin/env python3
"""Opt-in actual server + actual Flutter upload page, mock Android staging channel.
All HTTP bound to loopback. Synthetic temporary files/credentials only.
Usage: python3 tool/archive_upload_ui_real_lab.py /path/archive-server /path/flutter
"""
import contextlib
import http.server
import json
import os
import pathlib
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
import urllib.parse

APP = pathlib.Path(__file__).resolve().parents[1]
CHUNK = 4 * 1024 * 1024

def require(ok, label):
    if not ok:
        raise RuntimeError(label)

def run(server, flutter):
    with tempfile.TemporaryDirectory(prefix="archive-ui-real-") as temp:
        root = pathlib.Path(temp)
        archive, state = root/"archive", root/"state"
        events, fault = root/"events", root/"fault"
        events.touch()
        fault.write_text("pass")
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        upstream = f"http://127.0.0.1:{port}"
        admin = secrets.token_hex(32)
        tokens = [admin]
        env = dict(os.environ, ARCHIVE_AUTH_TOKEN=admin,
                   ARCHIVE_LISTEN_ADDR=f"127.0.0.1:{port}",
                   ARCHIVE_STORAGE_DIR=str(archive), ARCHIVE_STATE_DIR=str(state),
                   ARCHIVE_AUTO_CLEANUP="false", RUST_LOG="warn")
        def request(method, path, token=admin, data=None, raw=False, headers=None):
            hdr = {"Authorization": f"Bearer {token}"} if headers is None else headers
            if data is not None and not raw:
                data = json.dumps(data).encode()
                hdr["Content-Type"] = "application/json"
            req = urllib.request.Request(upstream+path, data=data, headers=hdr, method=method)
            try:
                with urllib.request.urlopen(req, timeout=10) as r:
                    return r.status, r.read(), r.headers.get("Content-Type", "application/octet-stream")
            except urllib.error.HTTPError as exc:
                return exc.code, exc.read(), exc.headers.get("Content-Type", "application/octet-stream")
        def issue(label, upload):
            status, data, _ = request("POST", "/api/admin/devices", data={
                "label":label, "permissions":{"read":True,"upload":upload,"delete":False}})
            require(status == 201, "fixture device issue")
            token=json.loads(data)["token"]
            tokens.append(token)
            return token
        lock = threading.Lock()
        class Relay(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.0"
            def log_message(self, *_):
                pass
            def relay(self):
                try:
                    length=int(self.headers.get("Content-Length", "0"))
                    if length < 0 or length > CHUNK+65536:
                        self.send_error(413); return
                    data=self.rfile.read(length) if length else None
                    hdr={k:v for k,v in self.headers.items()
                         if k.lower() in {"authorization","content-type","content-length","x-p2p-sha256"}}
                    label=self.command
                    if self.command=="POST" and "/chunk/" in self.path:
                        offset=urllib.parse.parse_qs(urllib.parse.urlsplit(self.path).query).get("offset",[""])[0]
                        label="CHUNK:"+offset if offset.isdecimal() and len(offset)<=12 else "CHUNK:invalid"
                    with lock:
                        with events.open("a") as f: f.write(label+"\n")
                    # The *first* 4MiB chunk reaches the actual server and its
                    # actual response drives UI progress; fault only the next chunk.
                    mode=fault.read_text()
                    if self.command=="POST" and "/chunk/" in self.path and f"offset={CHUNK}" in self.path:
                        if mode == "drop":
                            time.sleep(1.5)
                            self.close_connection=True
                            return
                        if mode == "hold":
                            time.sleep(8)
                            self.close_connection=True
                            return
                    status, body, ctype=request(self.command,self.path,data=data,raw=True,headers=hdr)
                    self.send_response(status)
                    self.send_header("Content-Type",ctype)
                    self.send_header("Content-Length",str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                except (OSError, ValueError, urllib.error.URLError):
                    self.close_connection=True
            do_GET=do_POST=do_DELETE=relay
        log=root/"server.log"
        with log.open("wb") as f:
            proc=subprocess.Popen([str(server)],cwd=root,env=env,stdout=f,stderr=f)
            try:
                for _ in range(100):
                    if proc.poll() is not None: raise RuntimeError("server failed to start")
                    try:
                        if request("GET","/api/health")[0]==200: break
                    except OSError: pass
                    time.sleep(.1)
                else: raise RuntimeError("health timeout")
                writer=issue("synthetic writer", True)
                reader=issue("synthetic reader", False)
                other=issue("synthetic second writer", True)
                with http.server.ThreadingHTTPServer(("127.0.0.1",0),Relay) as relay, \
                        http.server.ThreadingHTTPServer(("127.0.0.1",0),Relay) as alternate:
                    relay.daemon_threads=True
                    alternate.daemon_threads=True
                    thread=threading.Thread(target=relay.serve_forever,daemon=True); thread.start()
                    thread2=threading.Thread(target=alternate.serve_forever,daemon=True); thread2.start()
                    try:
                        ui_env=dict(os.environ, TEST_ARCHIVE_UI_ROOT=str(root),
                            TEST_ARCHIVE_UI_URL=f"http://127.0.0.1:{relay.server_port}",
                            TEST_ARCHIVE_UI_ALT_URL=f"http://127.0.0.1:{alternate.server_port}",
                            TEST_ARCHIVE_UI_WRITER=writer, TEST_ARCHIVE_UI_READER=reader,
                            TEST_ARCHIVE_UI_OTHER=other, TEST_ARCHIVE_UI_ADMIN=admin)
                        p=subprocess.run([str(flutter),"test","--no-pub","tool/archive_upload_ui_real_test.dart"],
                                         cwd=APP,env=ui_env,capture_output=True,text=True,timeout=160)
                        output=p.stdout+p.stderr
                        require(not any(token in output for token in tokens),"synthetic token leaked in test output")
                        if p.returncode:
                            # Test diagnostics have already been checked for synthetic tokens.
                            print(output[-12000:])
                            raise RuntimeError("real UI fixture failed")
                        print(output[-4000:])
                        require((archive/"测试/甲 文档.bin").read_bytes()==b"original A","first file mismatch")
                        require((archive/"测试/乙 文档.bin").read_bytes()==b"original B","second file mismatch")
                        expected=bytes(range(256))*24576
                        require((archive/"测试/恢复.bin").read_bytes()==expected,"resume file mismatch")
                        require(not (archive/"测试/取消.bin").exists(),"cancelled file published")
                        require(not list((state/"upload-resume").glob("*.part")),"orphan server stage remains")
                        print("PASS actual archive bytes, conflict preservation, resumed file, cancellation and no orphan stage")
                    finally:
                        relay.shutdown(); alternate.shutdown(); thread.join(timeout=5); thread2.join(timeout=5)
            finally:
                if proc.poll() is None: proc.terminate()
                try: proc.wait(timeout=5)
                except subprocess.TimeoutExpired: proc.kill(); proc.wait(timeout=5)
                require(not any(t.encode() in log.read_bytes() for t in tokens),"synthetic token leaked in server log")
if __name__=="__main__":
    run(pathlib.Path(sys.argv[1]).resolve(),pathlib.Path(sys.argv[2]).resolve())
