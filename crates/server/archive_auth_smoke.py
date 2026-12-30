"""Isolated, repeatable archive role/credential tests; no real data or network.

Run: python3 crates/server/archive_auth_smoke.py /path/to/archive-server
"""
import contextlib
import http.client
import hashlib
import urllib.parse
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


def verify(executable: pathlib.Path) -> None:
    with tempfile.TemporaryDirectory(prefix="p2p-archive-auth-") as temp:
        base = pathlib.Path(temp)
        archive = base / "archive"
        state = base / "security"
        master = secrets.token_hex(32)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        url = f"http://127.0.0.1:{port}"
        env = dict(os.environ, ARCHIVE_LISTEN_ADDR=f"127.0.0.1:{port}",
                   ARCHIVE_STORAGE_DIR=str(archive), ARCHIVE_AUTH_TOKEN=master,
                   ARCHIVE_STATE_DIR=str(state), ARCHIVE_AUTO_CLEANUP="false")

        def req(method, path, token=None, data=None, extra_headers=None, add_digest=True):
            headers = dict(extra_headers or {})
            if add_digest and path.startswith("/api/files/upload") and isinstance(data, bytes):
                headers.setdefault("X-P2P-SHA256", hashlib.sha256(data).hexdigest())
            if token:
                headers["Authorization"] = "Bearer " + token
            if isinstance(data, dict):
                headers["Content-Type"] = "application/json"
                data = json.dumps(data).encode()
            request = urllib.request.Request(url + path, data=data,
                                             method=method, headers=headers)
            try:
                with urllib.request.urlopen(request, timeout=4) as response:
                    return response.status, response.read()
            except urllib.error.HTTPError as error:
                return error.code, error.read()

        @contextlib.contextmanager
        def running():
            with open(base / "server.log", "ab") as log:
                process = subprocess.Popen([str(executable)], cwd=base, env=env,
                                           stdout=log, stderr=log)
                try:
                    for _ in range(80):
                        try:
                            if req("GET", "/api/health")[0] == 200:
                                break
                        except OSError:
                            pass
                        if process.poll() is not None:
                            raise RuntimeError("server exited before health check")
                        time.sleep(.1)
                    else:
                        raise RuntimeError("server did not start")
                    yield process
                finally:
                    process.terminate()
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()

        # Ignore the persistent reserved instance lock; only temporary
        # random stages are expected to disappear after an interrupted write.
        def stages():
            return [p for p in archive.glob(".p2p-stage-*")
                    if len(p.name.removeprefix(".p2p-stage-")) in (6,12)
                    and p.name.removeprefix(".p2p-stage-").isalnum()]

        role_reader = {"read": True, "upload": False, "delete": False}
        role_writer = {"read": True, "upload": True, "delete": False}

        def issue(label, permissions):
            code, body = req("POST", "/api/admin/devices", master,
                             {"label": label, "permissions": permissions})
            assert code == 201, code
            return json.loads(body)

        with running() as process:
            assert req("GET", "/api/session")[0] == 401
            assert json.loads(req("GET", "/api/session", master)[1])["admin"]
            print("PASS missing auth denied; bootstrap session is admin")

            reader = issue("Test phone", role_reader)
            writer = issue("Test PC", role_writer)
            assert reader["token"] != writer["token"]
            assert not json.loads(req("GET", "/api/session", reader["token"])[1])["admin"]
            print("PASS independent device credentials and session roles")

            code, devices = req("GET", "/api/admin/devices", master)
            assert code == 200 and len(json.loads(devices)) == 2
            assert reader["token"].encode() not in devices
            assert b"digest" not in devices
            assert req("GET", "/api/admin/devices", reader["token"])[0] == 403
            print("PASS device records visible only to admin, no token/digest disclosure")

            fixture = b"archive role fixture"
            assert req("POST", "/api/files/upload?path=private.txt", writer["token"], fixture)[0] == 200
            assert req("GET", "/api/files/download/private.txt", reader["token"])[1] == fixture
            print("PASS authorized writer uploads; reader downloads exact data")

            # The new download endpoint streams file bytes and a raw SHA256
            # trailer; old raw route retained for operator compatibility.
            code, verified = req("GET", "/api/files/download-verified/private.txt", reader["token"])
            assert code==200 and verified[:-32]==fixture and verified[-32:]==hashlib.sha256(fixture).digest()
            assert req("GET", "/api/files/download-verified/private.txt")[0] == 401
            verified_path = "/api/files/download-verified/private.txt"
            request = urllib.request.Request(url + verified_path, headers={"Authorization": "Bearer " + reader["token"]})
            with urllib.request.urlopen(request, timeout=4) as response:
                version = response.headers["X-P2P-Version"]
                assert len(version) == 64 and response.headers["X-P2P-File-Offset"] == "0"
                assert response.read() == fixture + hashlib.sha256(fixture).digest()
            offset = 7
            resume = {"X-P2P-Resume-Offset": str(offset), "X-P2P-Resume-Version": version}
            assert req("GET", verified_path, reader["token"], extra_headers=resume) == (200, fixture[offset:] + hashlib.sha256(fixture).digest())
            assert req("GET", verified_path, reader["token"], extra_headers={**resume, "X-P2P-Resume-Offset": str(len(fixture))}) == (200, hashlib.sha256(fixture).digest())
            assert req("GET", verified_path, reader["token"], extra_headers={**resume, "X-P2P-Resume-Version": "0"*64})[0] == 409
            assert req("GET", verified_path, reader["token"], extra_headers={**resume, "X-P2P-Resume-Offset": str(len(fixture)+1)})[0] == 416
            assert req("GET", verified_path, extra_headers=resume)[0] == 401
            assert req("GET", verified_path, reader["token"], extra_headers={"X-P2P-Resume-Offset": "invalid"})[0] == 400
            # A same-sized atomic replacement invalidates the old snapshot.
            assert req("POST", "/api/files/upload?path=private.txt", writer["token"], b"Z"*len(fixture))[0] == 200
            assert req("GET", verified_path, reader["token"], extra_headers=resume)[0] == 409
            assert req("POST", "/api/files/upload?path=private.txt", writer["token"], fixture)[0] == 200
            assert req("POST", "/api/files/upload?path=private.txt", writer["token"],
                       b"X"*len(fixture), extra_headers={"X-P2P-SHA256":hashlib.sha256(fixture).hexdigest()})[0] == 422
            assert req("POST", "/api/files/upload?path=private.txt", writer["token"],
                       fixture, add_digest=False)[0] == 400
            assert (archive/"private.txt").read_bytes()==fixture
            assert not stages()
            assert req("POST", "/api/files/upload?path=empty.bin", writer["token"], b"")[0] == 200
            assert req("GET", "/api/files/download-verified/empty.bin", reader["token"])[1] == hashlib.sha256(b"").digest()
            assert req("DELETE", "/api/files/empty.bin", master)[0] == 200
            print("PASS verified archive streaming, SHA-256 upload, corruption, zero bytes and version-bound resume")
            # PC constructs these endpoint paths segment-by-segment. Prove
            # that encoded filename characters never delete a shorter sibling.
            for name in ["report", "report#2.pdf", "100% 中文.pdf"]:
                assert req("POST", "/api/files/upload?" + urllib.parse.urlencode({"path":name}), writer["token"], b"fixture")[0] == 200
            for name in ["report#2.pdf", "100% 中文.pdf"]:
                assert req("DELETE", "/api/files/" + urllib.parse.quote(name, safe="/"), master)[0] == 200
                assert (archive/"report").read_bytes() == b"fixture"
            assert req("DELETE", "/api/files/report%3F2.pdf", master)[0] in (400,404)
            assert (archive/"report").read_bytes() == b"fixture"
            assert req("DELETE", "/api/files/report", master)[0] == 200
            print("PASS encoded filename deletion never targets shorter sibling")



            # Existing links cannot be followed, even before directory creation.
            outside = base / "outside"; outside.mkdir()
            (outside / "secret.txt").write_bytes(b"outside")
            (archive / "jump").symlink_to(outside, target_is_directory=True)
            (archive / "linked.txt").symlink_to(outside / "secret.txt")
            os.link(outside / "secret.txt", archive / "hardlink.txt")
            for forbidden in ["jump/secret.txt", "linked.txt", "hardlink.txt",
                              "../security/archive-devices.json", "name:stream", "COM1.txt",
                              ".p2p-stage-fake"]:
                encoded = urllib.parse.quote(forbidden, safe="/")
                assert req("GET", "/api/files/download/" + encoded, reader["token"])[0] in (400, 404)
                assert req("POST", "/api/files/upload?" + urllib.parse.urlencode({"path":forbidden}),
                           writer["token"], b"blocked")[0] == 400
            assert req("POST", "/api/files/upload?path=jump/new/escape.txt", writer["token"], b"x")[0] == 400
            assert not (outside / "new").exists()
            assert (outside / "secret.txt").read_bytes() == b"outside"
            files = json.loads(req("GET", "/api/files", reader["token"])[1])
            assert {f["relative_path"] for f in files} == {"private.txt"}
            assert req("DELETE", "/api/files/linked.txt", master)[0] == 404
            print("PASS links, hardlinks, path aliases and traversal denied without outside writes")

            def wait_for(predicate, message):
                for _ in range(100):
                    if predicate(): return
                    time.sleep(.03)
                raise AssertionError(message)

            def start_partial(token, path, total=100):
                before=set(stages())
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=4)
                conn.putrequest("POST", "/api/files/upload?" + urllib.parse.urlencode({"path":path}))
                conn.putheader("Authorization", "Bearer " + token)
                conn.putheader("Content-Length", str(total))
                expected=b"abcdef" if total==6 else b"abc"+b"x"*(total-3)
                conn.putheader("X-P2P-SHA256", hashlib.sha256(expected).hexdigest())
                conn.endheaders()
                conn.send(b"abc")
                wait_for(lambda: bool(set(stages()) - before), "no new in-progress stage")
                return conn

            active = start_partial(writer["token"], "private.txt")
            stage = stages()[0]
            assert req("POST", "/api/files/upload?path=private.txt", writer["token"], b"x")[0] == 503
            assert req("DELETE", "/api/files/private.txt", master)[0] == 503
            # Distinct path upload and deletion are not blocked by slow network I/O.
            assert req("POST", "/api/files/upload?path=other.txt", writer["token"], b"x")[0] == 200
            assert req("DELETE", "/api/files/other.txt", master)[0] == 200
            assert req("GET", "/api/files/download/" + stage.name, reader["token"])[0] == 404
            assert stage.name.encode() not in req("GET", "/api/files", reader["token"])[1]
            active.close()
            wait_for(lambda: not stages(), "orphan stage after disconnect")
            assert (archive / "private.txt").read_bytes() == fixture
            print("PASS same-path conflicts blocked; other upload/delete succeed during slow upload; stage hidden and disconnect preserves old file")

            revoked = issue("temporary uploader", role_writer)
            active = start_partial(revoked["token"], "revoked.txt", total=6)
            assert req("DELETE", "/api/admin/devices/" + revoked["device"]["id"], master)[0] == 204
            active.send(b"def")
            assert active.getresponse().status == 403
            active.close()
            wait_for(lambda: not stages(), "orphan after revoke")
            assert not (archive / "revoked.txt").exists()
            print("PASS revoked in-flight upload cannot commit")
            first=start_partial(writer["token"],"first.txt",total=6)
            second=start_partial(writer["token"],"second.txt",total=6)
            assert len(stages())==2
            second.send(b"def")
            assert second.getresponse().status==200
            second.close()
            first.send(b"def")
            assert first.getresponse().status==200
            first.close()
            for name in ("first.txt","second.txt"):
                assert (archive/name).read_bytes()==b"abcdef"
                assert req("DELETE","/api/files/"+name,master)[0]==200
            print("PASS two independent streaming uploads complete in reverse order")

            # Unknown-length streams must not bypass reservations.
            conn=http.client.HTTPConnection("127.0.0.1",port,timeout=4)
            conn.putrequest("POST","/api/files/upload?path=unknown.bin")
            conn.putheader("Authorization","Bearer "+writer["token"])
            conn.putheader("X-P2P-SHA256",hashlib.sha256(b"abc").hexdigest())
            conn.putheader("Transfer-Encoding","chunked")
            conn.endheaders()
            conn.send(b"3\r\nabc\r\n0\r\n\r\n")
            assert conn.getresponse().status==411
            conn.close()
            assert not (archive/"unknown.bin").exists()

            # A source outside the service changed a destination while the
            # network upload was in flight; fail closed rather than overwrite.
            assert req("POST","/api/files/upload?path=race.txt",writer["token"],b"oldold")[0]==200
            race=start_partial(writer["token"],"race.txt",total=6)
            (archive/"external.tmp").write_bytes(b"newnew")
            os.replace(archive/"external.tmp",archive/"race.txt")
            race.send(b"def")
            assert race.getresponse().status==409
            race.close()
            assert (archive/"race.txt").read_bytes()==b"newnew"
            assert req("DELETE","/api/files/race.txt",master)[0]==200
            print("PASS unknown length rejected; changed destination cannot be overwritten")


            # Pretend the archive is almost full without allocating gigabytes.
            reserved_fill=archive/"reserved-fill.bin"
            with reserved_fill.open("wb") as sparse:
                sparse.truncate(10*1024**3-len(fixture)-10)
            try:
                first=start_partial(writer["token"],"reserve-a.txt",total=6)
                assert req("POST","/api/files/upload?path=reserve-b.txt",writer["token"],b"12345")[0]==507
                assert req("POST","/api/files/upload?path=reserve-b.txt",writer["token"],b"1234")[0]==200
                first.send(b"def")
                assert first.getresponse().status==200
                first.close()
                quota=json.loads(req("GET","/api/quota",master)[1])
                assert quota["used_bytes"]==10*1024**3
                for name in ("reserve-a.txt","reserve-b.txt"):
                    assert req("DELETE","/api/files/"+name,master)[0]==200
                interrupted=start_partial(writer["token"],"interrupted.txt",total=6)
                assert req("POST","/api/files/upload?path=reserved.txt",writer["token"],b"12345")[0]==507
                interrupted.close()
                wait_for(lambda:not stages(),"abandoned reservation stage not cleared")
                assert req("POST","/api/files/upload?path=reserved.txt",writer["token"],b"0123456789")[0]==200
                assert req("DELETE","/api/files/reserved.txt",master)[0]==200
            finally:
                reserved_fill.unlink()
            print("PASS concurrent quota reservations never overcommit and cancel releases capacity")

            # Sparse file simulates the 10 GiB quota without allocating gigabytes.
            filler = archive / "filler.bin"
            with filler.open("wb") as sparse:
                sparse.truncate(10 * 1024**3 - len(fixture) - 2)
            try:
                assert req("POST", "/api/files/upload?path=private.txt", writer["token"], fixture + b"overflow")[0] == 507
                assert (archive / "private.txt").read_bytes() == fixture
                assert not stages()
                assert req("POST", "/api/files/upload?path=private.txt", writer["token"], b"replacement")[0] == 200
                assert (archive / "private.txt").read_bytes() == b"replacement"
            finally:
                filler.unlink()
            assert req("POST", "/api/files/upload?path=private.txt", writer["token"], fixture)[0] == 200
            print("PASS quota rejection leaves previous version intact; atomic replacement succeeds")

            (archive / "jump").unlink(); (archive / "linked.txt").unlink(); (archive / "hardlink.txt").unlink()


            assert req("GET", "/api/files", reader["token"])[0] == 200
            assert req("POST", "/api/files/upload?path=forbidden.txt", reader["token"], b"x")[0] == 403
            assert not (archive / "forbidden.txt").exists()
            print("PASS read-only device cannot upload")

            for token in [reader["token"], writer["token"]]:
                assert req("DELETE", "/api/files/private.txt", token)[0] == 403
            assert (archive / "private.txt").read_bytes() == fixture
            print("PASS delete without explicit permission denied")

            assert req("POST", "/api/settings/cleanup", reader["token"],
                       {"auto_cleanup_enabled": True, "retention_days": 3})[0] == 403
            assert req("POST", "/api/peers/heartbeat", writer["token"],
                       {"device_id": "fake", "iroh_node_id": "fake"})[0] == 403
            assert req("POST", "/api/admin/devices", writer["token"],
                       {"label": "attack", "permissions": role_writer})[0] == 403
            print("PASS non-admin cannot change settings, spoof heartbeat or issue credentials")

            pc_id = "d54207da194977dcf46adbfec2bc2e75b52d5a8a42184fedfdc00024f0e3e8da"
            heartbeat = {"device_id":"test PC", "iroh_node_id":pc_id,
                         "reachability":{"wire":1,"direct_addrs":["192.168.1.5:4321","192.168.1.5:4321"],
                                         "relay_url":"https://relay.example.test"}}
            assert req("POST","/api/peers/heartbeat",master,heartbeat)[0] == 200
            peers=json.loads(req("GET","/api/peers",reader["token"])[1])
            assert len(peers)==1 and peers[0]["iroh_node_id"]==pc_id and peers[0]["online"]
            assert peers[0]["reachability"] == {"wire":1,"direct_addrs":["192.168.1.5:4321"],
                                                 "relay_url":"https://relay.example.test/"}
            assert req("GET","/api/peers")[0] == 401
            for bad in [
                {"wire":1,"direct_addrs":["127.0.0.1:4321"],"relay_url":None},
                {"wire":2,"direct_addrs":[],"relay_url":None},
                {"wire":1,"direct_addrs":[],"relay_url":"http://relay.example.test"},
                {"wire":1,"direct_addrs":["192.168.1.5:4321"]*17,"relay_url":None}
            ]:
                assert req("POST","/api/peers/heartbeat",master,{**heartbeat,"reachability":bad})[0] == 400
            print("PASS private reachability metadata authorized, bounded, normalized and identity-bound")


            registry = (state / "archive-devices.json").read_text()
            assert master not in registry and reader["token"] not in registry and writer["token"] not in registry
            assert not (archive / "archive-devices.json").exists()
            print("PASS credential digests kept outside shared archive")

            delete_device = issue("Manager", {"read": True, "upload": False, "delete": True})
            assert req("DELETE", "/api/files/private.txt", delete_device["token"])[0] == 200
            print("PASS deliberate per-device deletion grant works")

            assert req("DELETE", "/api/admin/devices/" + reader["device"]["id"], master)[0] == 204
            assert req("GET", "/api/files", reader["token"])[0] == 401
            assert req("GET", "/api/files", writer["token"])[0] == 200
            print("PASS revoke one device without affecting others")

            # Verify actual private resumable upload state survives the same
            # process crash used below for orphan-stage recovery.
            def upload_start(token,path,payload,digest=None):
                return req("POST","/api/files/upload-resume/start",token,
                           {"path":path,"size_bytes":len(payload),"sha256":digest or hashlib.sha256(payload).hexdigest()})
            def upload_chunk(token,id,offset,data,digest=None):
                return req("POST",f"/api/files/upload-resume/chunk/{id}?offset={offset}",token,data,
                           extra_headers={"X-P2P-SHA256":digest or hashlib.sha256(data).hexdigest()})
            def upload_finish(token,id):
                return req("POST",f"/api/files/upload-resume/finish/{id}",token,b"")
            def upload_cancel(token,id):
                return req("DELETE",f"/api/upload-resume/{id}",token)
            def resume_part(id):
                return state/"upload-resume"/(id+".part")
            def resume_meta(id):
                return state/"upload-resume"/(id+".json")
            payload=(b"0123456789abcdef"*(384*1024))  # 6 MiB
            assert req("POST","/api/files/upload?path=resume-upload.bin",writer["token"],b"old verified")[0]==200
            code,body=upload_start(writer["token"],"resume-upload.bin",payload)
            assert code==200,(code,body)
            resume_id=json.loads(body)["id"]
            assert json.loads(body)["offset"]==0
            chunk_size=4*1024**2
            assert upload_chunk(writer["token"],resume_id,0,b"bad",digest="0"*64)[0]==422
            code,body=upload_chunk(writer["token"],resume_id,0,payload[:chunk_size])
            assert code==200,(code,body)
            assert json.loads(body)["offset"]==chunk_size
            assert upload_chunk(writer["token"],resume_id,0,b"bad")[0]==409
            assert upload_finish(writer["token"],resume_id)[0]==409
            other=issue("another writer",role_writer)
            assert upload_chunk(other["token"],resume_id,chunk_size,b"bad")[0]==404
            assert upload_finish(other["token"],resume_id)[0]==404
            assert (archive/"resume-upload.bin").read_bytes()==b"old verified"
            assert not any("upload-resume" in f["relative_path"] for f in json.loads(req("GET","/api/files",master)[1]))
            # A competing writer changes the original target: never publish stale upload.
            assert req("POST","/api/files/upload?path=conflict.bin",writer["token"],b"old")[0]==200
            code,body=upload_start(writer["token"],"conflict.bin",b"abcdef")
            assert code==200
            conflict=json.loads(body)["id"]
            assert upload_chunk(writer["token"],conflict,0,b"abcdef")[0]==200
            assert req("POST","/api/files/upload?path=conflict.bin",writer["token"],b"new")[0]==200
            assert upload_finish(writer["token"],conflict)[0]==409
            assert (archive/"conflict.bin").read_bytes()==b"new"
            assert upload_cancel(other["token"],conflict)[0]==404
            assert upload_cancel(writer["token"],conflict)[0]==204
            assert upload_cancel(writer["token"],conflict)[0]==404
            assert not resume_part(conflict).exists() and not resume_meta(conflict).exists()
            assert (archive/"conflict.bin").read_bytes()==b"new"
            # Each block may be correct by itself but the full file must match.
            code,body=upload_start(writer["token"],"bad-upload.bin",b"good")
            assert code==200
            bad=json.loads(body)["id"]
            assert upload_chunk(writer["token"],bad,0,b"evil")[0]==200
            assert upload_finish(writer["token"],bad)[0]==422
            assert not (archive/"bad-upload.bin").exists()
            print("PASS resumable upload validates chunk digest/offset, full hash, owner isolation and changed destination")
            # Guarded desktop synchronization must never silently replace a
            # remote edit or resurrect a remotely deleted confirmed file.
            def guarded_start(path,data,baseline=None):
                return req("POST","/api/files/upload-resume/start",writer["token"],
                           {"path":path,"size_bytes":len(data),"sha256":hashlib.sha256(data).hexdigest(),
                            "guarded":True,"base_sha256":baseline})
            assert req("POST","/api/files/upload?path=guarded.txt",writer["token"],b"baseline")[0]==200
            assert guarded_start("guarded.txt",b"local edit")[0]==409
            assert (archive/"guarded.txt").read_bytes()==b"baseline"
            code,body=guarded_start("guarded.txt",b"local edit",hashlib.sha256(b"baseline").hexdigest())
            assert code==200,(code,body)
            guarded_id=json.loads(body)["id"]
            assert upload_chunk(writer["token"],guarded_id,0,b"local edit")[0]==200
            assert upload_finish(writer["token"],guarded_id)[0]==200
            assert (archive/"guarded.txt").read_bytes()==b"local edit"
            previous=hashlib.sha256(b"local edit").hexdigest()
            assert req("POST","/api/files/upload?path=guarded.txt",writer["token"],b"remote edit")[0]==200
            assert guarded_start("guarded.txt",b"new local",previous)[0]==409
            assert (archive/"guarded.txt").read_bytes()==b"remote edit"
            assert req("DELETE","/api/files/guarded.txt",master)[0]==200
            assert guarded_start("guarded.txt",b"new local",previous)[0]==409
            assert not (archive/"guarded.txt").exists()
            code,body=guarded_start("guarded-new.txt",b"new")
            assert code==200
            guarded_id=json.loads(body)["id"]
            assert upload_chunk(writer["token"],guarded_id,0,b"new")[0]==200
            assert upload_finish(writer["token"],guarded_id)[0]==200
            # If exact bytes already exist, first guarded retry is idempotent.
            code,body=guarded_start("guarded-new.txt",b"new")
            assert code==200 and json.loads(body)["completed"]
            assert req("DELETE","/api/files/guarded-new.txt",master)[0]==200
            print("PASS guarded first sync conflict, matched baseline update, remote edit/delete protection and idempotency")
            # Admin preview binds an explicit replacement to both complete
            # content and exact file snapshot; an ordinary device cannot use it.
            path = "explicit-overwrite.txt"
            assert req("POST","/api/files/upload?path="+path,master,b"remote one")[0]==200
            preview_path="/api/admin/conflict-preview"
            # The original reader was revoked earlier; distinguish an expired
            # credential (401) from a live read-only grant lacking admin rights (403).
            assert req("POST",preview_path,reader["token"],{"path":path})[0]==401
            active_reader=issue("Preview read-only fixture",role_reader)
            assert req("POST",preview_path,active_reader["token"],{"path":path})[0]==403
            assert req("POST",preview_path,writer["token"],{"path":path})[0]==403
            assert req("POST",preview_path,master,{"path":"../outside"})[0]==400
            code,body=req("POST",preview_path,master,{"path":path})
            assert code==200
            preview=json.loads(body)
            assert preview["state"]=="present" and preview["sha256"]==hashlib.sha256(b"remote one").hexdigest()
            assert preview["size_bytes"]==len(b"remote one")
            explicit={"path":path,"size_bytes":len(b"local approved"),"sha256":hashlib.sha256(b"local approved").hexdigest(),
                      "guarded":True,"base_sha256":preview["sha256"],"expected_base_version":preview["version"]}
            assert req("POST","/api/files/upload-resume/start",writer["token"],explicit)[0]==403
            # A replacement with exactly the same contents still invalidates
            # the original preview; no mutation until explicit re-preview.
            assert req("POST","/api/files/upload?path="+path,master,b"remote one")[0]==200
            assert req("POST","/api/files/upload-resume/start",master,explicit)[0]==409
            assert (archive/path).read_bytes()==b"remote one"
            preview=json.loads(req("POST",preview_path,master,{"path":path})[1])
            explicit["expected_base_version"]=preview["version"]
            assert req("POST","/api/files/upload-resume/start",master,{**explicit,"base_sha256":"0"*64})[0]==409
            assert req("POST","/api/files/upload-resume/start",master,{**explicit,"base_sha256":None})[0]==400
            code,body=req("POST","/api/files/upload-resume/start",master,explicit)
            assert code==200,(code,body)
            explicit_id=json.loads(body)["id"]
            assert upload_chunk(master,explicit_id,0,b"local approved")[0]==200
            assert upload_finish(master,explicit_id)[0]==200
            assert (archive/path).read_bytes()==b"local approved"
            assert any((record/"content").read_bytes()==b"remote one" for record in (state/"archive-history").iterdir())
            assert req("POST","/api/files/upload-resume/start",master,explicit)[0]==409
            assert req("DELETE","/api/files/"+path,master)[0]==200
            assert json.loads(req("POST",preview_path,master,{"path":path})[1])=={"state":"absent"}
            print("PASS admin-only conflict preview binds exact snapshot and old digest; stale preview rejected; old version retained")

            # P1-2: a disconnected source is identical, but the original
            # destination changed. One explicitly previewed replacement
            # must create a new scope, not leave the confirmed overwrite
            # blocked for the staging TTL or rebind silently.
            for changed in ("modified","deleted"):
                path="stale-resume-"+changed+".txt"
                old_bytes=b"original remote"
                desired=b"same source bytes"
                assert req("POST","/api/files/upload?path="+path,master,old_bytes)[0]==200
                plan={"path":path,"size_bytes":len(desired),"sha256":hashlib.sha256(desired).hexdigest(),
                      "guarded":True,"base_sha256":hashlib.sha256(old_bytes).hexdigest()}
                code,body=req("POST","/api/files/upload-resume/start",master,plan)
                assert code==200,(code,body)
                stale_id=json.loads(body)["id"]
                assert upload_chunk(master,stale_id,0,desired[:4])[0]==200
                if changed=="modified":
                    replacement=b"edited by other writer"
                    assert req("POST","/api/files/upload?path="+path,writer["token"],replacement)[0]==200
                else:
                    assert req("DELETE","/api/files/"+path,master)[0]==200
                assert req("POST","/api/files/upload-resume/start",master,plan)[0]==409
                preview=json.loads(req("POST",preview_path,master,{"path":path})[1])
                if changed=="modified":
                    assert preview["state"]=="present"
                    latest={**plan,"base_sha256":preview["sha256"]}
                    approved={**latest,"expected_base_version":preview["version"]}
                    # Even knowing the new digest is not a confirmed preview.
                    assert req("POST","/api/files/upload-resume/start",master,latest)[0]==409
                    assert req("POST","/api/files/upload-resume/start",master,
                               {**approved,"expected_base_version":"0"*64})[0]==409
                    assert (archive/path).read_bytes()==replacement
                else:
                    assert preview=={"state":"absent"}
                    latest={**plan,"base_sha256":None}
                    approved={**latest,"expected_base_absent":True}
                    # Ordinary first-sync absent baseline cannot reset the
                    # stale stage without the explicit confirmation field.
                    assert req("POST","/api/files/upload-resume/start",master,latest)[0]==409
                    assert req("POST","/api/files/upload-resume/start",writer["token"],approved)[0]==403
                    assert req("POST","/api/files/upload-resume/start",master,
                               {**approved,"base_sha256":"1"*64})[0]==400
                    # Reappearance invalidates a previewed absence even
                    # if the reappearing bytes match the desired source.
                    assert req("POST","/api/files/upload?path="+path,writer["token"],desired)[0]==200
                    assert req("POST","/api/files/upload-resume/start",master,approved)[0]==409
                    assert (archive/path).read_bytes()==desired
                    assert req("DELETE","/api/files/"+path,master)[0]==200
                    assert not (archive/path).exists()
                assert resume_part(stale_id).read_bytes()==desired[:4]
                code,body=req("POST","/api/files/upload-resume/start",master,approved)
                assert code==200,(code,body)
                fresh=json.loads(body)
                fresh_id=fresh["id"]
                assert fresh_id!=stale_id and fresh["offset"]==0
                assert not resume_part(stale_id).exists() and not resume_meta(stale_id).exists()
                assert upload_chunk(master,stale_id,4,desired[4:])[0]==404
                assert upload_finish(master,stale_id)[0]==404
                assert upload_chunk(master,fresh_id,0,desired)[0]==200
                assert upload_finish(master,fresh_id)[0]==200
                assert (archive/path).read_bytes()==desired
                assert req("DELETE","/api/files/"+path,master)[0]==200
            print("PASS interrupted same-source upload can be explicitly re-previewed after remote modification or deletion; old ID is fenced")



            # Revoked access and actual committed-space changes between
            # staging and finish must not publish an unauthorized/overquota file.
            revoked_upload=issue("revoke staged upload",role_writer)
            code,body=upload_start(revoked_upload["token"],"revoked-resume.bin",b"abcdef")
            assert code==200
            revoked_id=json.loads(body)["id"]
            assert upload_chunk(revoked_upload["token"],revoked_id,0,b"abc")[0]==200
            # Snapshot only this isolated fixture's private stage to
            # simulate a crash between durable revoke and cleanup below.
            revoked_meta_before=resume_meta(revoked_id).read_bytes()
            revoked_part_before=resume_part(revoked_id).read_bytes()
            # Fill the bounded staging slots with idle partials from this
            # one device. The original writer's unrelated resume must stay.
            idle_ids=[]
            def add_idle():
                path=f"idle-revoked-{len(idle_ids)}-{secrets.token_hex(4)}.bin"
                code,body=upload_start(revoked_upload["token"],path,b"idle bytes")
                assert code==200,(code,body)
                idle_ids.append(json.loads(body)["id"])
            while len(list((state/"upload-resume").glob("*.json")))<8:
                add_idle()
            assert idle_ids
            assert upload_start(other["token"],"staging-fairness.bin",b"healthy")[0]==507
            assert upload_cancel(active_reader["token"],idle_ids[0])[0]==403
            assert upload_cancel(other["token"],idle_ids[0])[0]==404
            own=idle_ids.pop()
            assert upload_cancel(revoked_upload["token"],own)[0]==204
            assert not resume_meta(own).exists()
            code,body=upload_start(other["token"],"staging-fairness.bin",b"healthy")
            assert code==200,(code,body)
            admin_cancel_id=json.loads(body)["id"]
            assert upload_cancel(master,admin_cancel_id)[0]==204
            assert not resume_part(admin_cancel_id).exists()
            # The cancel route must not shadow legitimate archive paths
            # under upload-resume/, including names that look like IDs.
            archive_name="upload-resume/"+revoked_id
            assert req("POST","/api/files/upload?path="+archive_name,master,b"archive file")[0]==200
            assert req("DELETE","/api/files/"+archive_name,master)[0]==200
            assert resume_meta(revoked_id).exists()
            add_idle()
            assert upload_start(other["token"],"staging-fairness.bin",b"healthy")[0]==507

            # Revoke while a same-path chunk is actively reading its body.
            # A read-only preview probe shows when that lease is in force.
            for attempt in range(5):
                inflight=http.client.HTTPConnection("127.0.0.1",port,timeout=4)
                inflight.putrequest("POST",f"/api/files/upload-resume/chunk/{revoked_id}?offset=3")
                inflight.putheader("Authorization","Bearer "+revoked_upload["token"])
                inflight.putheader("Content-Length","3")
                inflight.putheader("X-P2P-SHA256",hashlib.sha256(b"def").hexdigest())
                inflight.endheaders()
                inflight.send(b"d")
                # The probe also briefly takes this lease. Let the chunk
                # enter first; if the probe wins admission, close and retry
                # the unchanged, incomplete chunk rather than race forever.
                time.sleep(.1)
                if req("POST",preview_path,master,{"path":"revoked-resume.bin"})[0]==503:
                    break
                inflight.close()
                wait_for(lambda: req("POST",preview_path,master,{"path":"revoked-resume.bin"})[0]==200,
                         "previous incomplete chunk lease did not drain")
            else:
                raise AssertionError("resume chunk did not acquire path lease")
            try:
                assert upload_cancel(master,revoked_id)[0]==503
                assert req("DELETE","/api/admin/devices/"+revoked_upload["device"]["id"],master)[0]==204
                assert all(not resume_part(i).exists() and not resume_meta(i).exists() for i in idle_ids)
                assert resume_part(resume_id).exists(), "unrelated writer's staging lost"
                # The active stage is protected until its lease drains, but
                # healthy writers have regained the other slots immediately.
                assert resume_part(revoked_id).exists()
                code,body=upload_start(other["token"],"staging-fairness.bin",b"healthy")
                assert code==200,(code,body)
                assert upload_cancel(other["token"],json.loads(body)["id"])[0]==204
                inflight.send(b"ef")
                assert inflight.getresponse().status==403
            finally:
                inflight.close()
            wait_for(lambda: not resume_part(revoked_id).exists() and not resume_meta(revoked_id).exists(),
                     "revoked active stage leaked after lease drained")
            print("PASS owner/admin cancellation isolates live grants; revoke frees idle staging capacity and drains active lease safely")
            # Earlier negative tests may trigger the configured source budget;
            # an explicit 429 is also a denial, never an authorized commit.
            assert upload_chunk(revoked_upload["token"],revoked_id,3,b"def")[0] in (401,403,429)
            assert upload_finish(revoked_upload["token"],revoked_id)[0] in (401,403,429)
            assert not (archive/"revoked-resume.bin").exists()
            code,body=upload_start(writer["token"],"quota-resume.bin",b"abcdef")
            assert code==200
            quota_id=json.loads(body)["id"]
            assert upload_chunk(writer["token"],quota_id,0,b"abcdef")[0]==200
            current=json.loads(req("GET","/api/quota",master)[1])["used_bytes"]
            filler=archive/"finish-quota.bin"
            with filler.open("wb") as f:
                f.truncate(10*1024**3-current-5)
            try:
                assert upload_finish(writer["token"],quota_id)[0]==507
                assert not (archive/"quota-resume.bin").exists()
            finally:
                filler.unlink()
            assert upload_finish(writer["token"],quota_id)[0]==200
            assert (archive/"quota-resume.bin").read_bytes()==b"abcdef"
            assert req("DELETE","/api/files/quota-resume.bin",master)[0]==200
            print("PASS resumable upload revalidates revoked credentials and committed quota at final publication")


            # Persisted cleanup configuration is independent of environment.
            policy={"auto_cleanup_enabled":False,"retention_days":17}
            assert req("POST","/api/settings/cleanup",master,policy)[0] == 200
            assert json.loads(req("GET","/api/settings/cleanup",master)[1]) == policy
            assert req("POST","/api/settings/cleanup",master,{"auto_cleanup_enabled":True,"retention_days":0})[0] == 400
            assert json.loads(req("GET","/api/settings/cleanup",master)[1]) == policy
            policy_file=state/"cleanup-policy.json"
            backup=policy_file.read_bytes()
            policy_file.unlink()
            policy_file.mkdir()
            assert req("POST","/api/settings/cleanup",master,{"auto_cleanup_enabled":True,"retention_days":20})[0] == 500
            assert json.loads(req("GET","/api/settings/cleanup",master)[1]) == policy
            policy_file.rmdir()
            policy_file.write_bytes(backup)
            print("PASS cleanup policy persisted atomically; invalid or failed update preserves effective settings")
            # Hold an upload open, verify second root owner cannot enter, then
            # kill the server rather than gracefully dropping the temporary file.
            assert req("POST","/api/files/upload?path=crash.txt",writer["token"],b"verified old")[0] == 200
            unfinished=start_partial(writer["token"],"crash.txt")
            orphan=stages()[0]
            with socket.socket() as sock:
                sock.bind(("127.0.0.1",0))
                other_port=sock.getsockname()[1]
            duplicate=subprocess.run([str(executable)],cwd=base,
                env=dict(env,ARCHIVE_LISTEN_ADDR=f"127.0.0.1:{other_port}",ARCHIVE_STATE_DIR=str(base/"other-state")),
                capture_output=True,timeout=4)
            assert duplicate.returncode != 0 and b"already active" in duplicate.stderr + duplicate.stdout
            assert orphan.exists()
            process.kill()
            process.wait(timeout=5)
            unfinished.close()
            assert orphan.exists(), "crash did not leave a stage"
            assert (archive/"crash.txt").read_bytes()==b"verified old"
            # A simulated previously persisted private stage belonging to
            # the durably revoked upload owner must not survive startup.
            resume_meta(revoked_id).write_bytes(revoked_meta_before)
            resume_part(revoked_id).write_bytes(revoked_part_before)

        with running():
            assert not resume_meta(revoked_id).exists() and not resume_part(revoked_id).exists()
            assert not orphan.exists() and not stages()
            assert (archive/"crash.txt").read_bytes()==b"verified old"
            assert json.loads(req("GET","/api/settings/cleanup",master)[1]) == policy
            print("PASS exclusive archive root, abrupt process kill and orphan-stage recovery; cleanup policy survives restart")
            code,body=upload_start(writer["token"],"resume-upload.bin",payload)
            assert code==200,(code,body)
            progress=json.loads(body)
            assert progress["id"]==resume_id and progress["offset"]==chunk_size
            assert (archive/"resume-upload.bin").read_bytes()==b"old verified"
            code,body=upload_chunk(writer["token"],resume_id,chunk_size,payload[chunk_size:])
            assert code==200 and json.loads(body)["offset"]==len(payload)
            assert upload_finish(writer["token"],resume_id)[0]==200
            assert (archive/"resume-upload.bin").read_bytes()==payload
            assert not (state/"upload-resume"/(resume_id+".part")).exists()
            assert not (state/"upload-resume"/(resume_id+".json")).exists()
            assert req("DELETE","/api/files/resume-upload.bin",master)[0]==200
            print("PASS actual server restart resumes 6 MiB upload after 4 MiB; verified atomic replacement")

            assert req("GET", "/api/files", reader["token"])[0] == 401
            assert req("GET", "/api/files", writer["token"])[0] == 200
            print("PASS revocation and other authorization survive service restart")
            # Same actual socket source, changing untrusted forwarded header
            # cannot reset its budget. Authenticate legitimate traffic first.
            assert json.loads(req("GET", "/api/health")[1]) == {"status": "ok"}
            for index in range(6):
                assert req("GET", "/api/session", secrets.token_hex(32),
                    extra_headers={"X-Forwarded-For": f"192.0.2.{index+1}"})[0] == 401
            assert req("GET", "/api/session", secrets.token_hex(32),
                extra_headers={"X-Forwarded-For": "198.51.100.2"})[0] == 429
            assert req("GET", "/api/session", writer["token"])[0] == 200
            assert req("GET", "/api/session", master)[0] == 200
            assert req("GET", "/api/session", master,
                extra_headers={"X-Large-Header": "a" * (17 * 1024)})[0] == 431
            print("PASS failure throttling uses actual source, valid credentials survive, oversized headers denied")
            print("PASS public health exposes liveness only")


        malformed = dict(env, ARCHIVE_STATE_DIR=str(archive / "forbidden-state"))
        exit_result = subprocess.run([str(executable)], cwd=base, env=malformed,
                                     capture_output=True, timeout=4)
        assert exit_result.returncode != 0
        assert not (archive / "forbidden-state" / "archive-devices.json").exists()
        print("PASS authorization store cannot be placed inside shared data")


if __name__ == "__main__":
    verify(pathlib.Path(sys.argv[1]).resolve())

