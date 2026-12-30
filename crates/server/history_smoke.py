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

def verify(executable, desktop=None):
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
            # History list, preview and restoration require admin. Cursor is
            # bounded and does not expose server paths or private credentials.
            code, result = request("POST", "/api/admin/devices", {
                "label":"fixture","permissions":{"read":True,"upload":True,"delete":True}})
            assert code == 201
            device = json.loads(result)["token"]
            page = json.loads(request("GET","/api/admin/history?limit=1")[1])
            assert len(page["versions"]) == 1 and page["total_records"] == 3
            assert page["history_used_bytes"] == page["history_limit_bytes"] == 12
            all_versions = list(page["versions"])
            while page["next_after"]:
                page = json.loads(request("GET","/api/admin/history?limit=1&after="+page["next_after"])[1])
                all_versions.extend(page["versions"])
            assert len({v["id"] for v in all_versions}) == 3
            assert request("GET","/api/admin/history?limit=51")[0] == 400
            chosen = next(v for v in all_versions if v["sha256"]==hashlib.sha256(b"aaaa").hexdigest())
            route = "/api/admin/history/"+chosen["id"]
            assert request("GET","/api/admin/history",auth=device)[0] == 403
            assert request("GET",route+"/preview",auth=device)[0] == 403
            assert request("POST",route+"/restore",{"expected_current":{"state":"absent"}},auth=device)[0] == 403
            # Old independent grants default to no history privileges.
            device_route="/api/history/"+chosen["id"]
            assert request("GET","/api/history",auth=device)[0] == 403
            assert request("POST",device_route+"/restore",{"expected_current":{"state":"absent"}},auth=device)[0] == 403
            invalid={"read":True,"upload":True,"delete":False,"history_restore":True}
            assert request("POST","/api/admin/devices",{"label":"invalid history grant","permissions":invalid})[0]==400
            read_perm={"read":True,"upload":False,"delete":False,"history_read":True}
            code,result=request("POST","/api/admin/devices",{"label":"history reader","permissions":read_perm})
            assert code==201
            history_reader=json.loads(result)
            restore_perm={"read":True,"upload":True,"delete":False,"history_read":True,"history_restore":True}
            code,result=request("POST","/api/admin/devices",{"label":"history restorer","permissions":restore_perm})
            assert code==201
            history_restorer=json.loads(result)
            assert request("GET","/api/history",auth=history_reader["token"])[0]==200
            assert request("GET",device_route+"/preview",auth=history_reader["token"])[0]==200
            assert request("GET","/api/admin/history",auth=history_reader["token"])[0]==403
            assert request("POST",device_route+"/restore",{"expected_current":{"state":"absent"}},auth=history_reader["token"])[0]==403
            expected = json.loads(request("GET",route+"/preview")[1])["current"]
            assert expected == {"state":"absent"}
            assert request("POST",route+"/restore",{})[0] == 422
            assert request("POST",route+"/restore",{"expected_current":expected})[0] == 200
            assert request("GET","/api/files/download/doc.txt")[1] == b"aaaa"
            assert request("POST",route+"/restore",{"expected_current":expected})[0] == 409
            current = json.loads(request("GET",route+"/preview")[1])["current"]
            assert current["state"] == "present"
            other = next(v for v in all_versions if v["sha256"]==hashlib.sha256(b"bbbb").hexdigest())
            replace_route = "/api/admin/history/"+other["id"]
            assert request("POST",replace_route+"/restore",{"expected_current":current})[0] == 507
            assert request("GET","/api/files/download/doc.txt")[1] == b"aaaa"
            print("PASS admin-only pagination and preview, restore deleted file, stale precondition and full-history rejection")
        env["ARCHIVE_HISTORY_BYTES"]="20"
        with running():
            if desktop:
                lab = subprocess.run([desktop,url,token,other["id"]],capture_output=True,text=True,timeout=60)
                assert lab.returncode==0, lab.stderr
                assert "PASS exact desktop history" in lab.stdout
                print(lab.stdout.strip())
            else:
                assert request("POST",replace_route+"/restore",{"expected_current":current})[0] == 200
            assert request("GET","/api/files/download/doc.txt")[1] == b"bbbb"
            previous = next((v,b,d) for v,b,d in versions() if v["reason"]=="restore")
            assert previous[1] == b"aaaa"
            # Tampered history must not replace current archive contents.
            tampered = next((v,b,d) for v,b,d in versions() if b==b"cccc")
            (tampered[2]/"content").write_bytes(b"xxxx")
            broken = "/api/admin/history/"+tampered[0]["id"]
            current = json.loads(request("GET",broken+"/preview")[1])["current"]
            assert request("POST",broken+"/restore",{"expected_current":current})[0] == 500
            assert request("GET","/api/files/download/doc.txt")[1] == b"bbbb"
            print("PASS overwrite restore snapshots current version; corrupted historical bytes cannot overwrite archive")
            # The separate restore grant survives restart; ordinary and
            # read-only history credentials still cannot perform restoration.
            device_route="/api/history/"+chosen["id"]
            restored_preview=json.loads(request("GET",device_route+"/preview",auth=history_restorer["token"])[1])
            assert request("POST",device_route+"/restore",{"expected_current":restored_preview["current"]},auth=history_restorer["token"])[0]==200
            assert request("GET","/api/files/download/doc.txt")[1]==b"aaaa"
            assert request("DELETE","/api/admin/devices/"+history_restorer["device"]["id"])[0]==204
            assert request("GET","/api/history",auth=history_restorer["token"])[0] in (401,429)
            print("PASS separate opt-in history read/restore grants, restart persistence, precondition and revocation")
            # The history capacity is again full. Preview is read-only and
            # even an independent history reader cannot permanently delete.
            page = json.loads(request("GET","/api/admin/history")[1])
            assert page["history_used_bytes"] == 20
            assert upload("other.txt",b"eeee") == 507
            assert request("DELETE","/api/files/other.txt")[0] == 507
            purge_id = page["versions"][-1]["id"]
            purge_route = "/api/admin/history/"+purge_id
            assert request("GET",purge_route+"/purge-preview",auth=history_reader["token"])[0]==403
            assert request("POST",purge_route+"/purge",{"confirmation":"0"*64},auth=history_reader["token"])[0]==403
            assert request("GET","/api/admin/history/not-a-sha/purge-preview")[0]==400
            preview = json.loads(request("GET",purge_route+"/purge-preview")[1])
            assert preview["version"]["id"]==purge_id
            assert request("POST",purge_route+"/purge",{})[0]==422
            assert request("POST",purge_route+"/purge",{"confirmation":"0"*64})[0]==409
            assert json.loads(request("GET","/api/admin/history")[1])["history_used_bytes"]==20
            assert request("GET","/api/files/download/other.txt")[1]==b"dddd"
        with running():
            # Preview issued for the previous process is no longer valid.
            assert request("POST",purge_route+"/purge",{"confirmation":preview["confirmation"]})[0]==409
            before=json.loads(request("GET","/api/admin/history")[1])
            confirmed=json.loads(request("GET",purge_route+"/purge-preview")[1])
            if desktop:
                lab=subprocess.run([desktop,url,token,purge_id,"purge"],capture_output=True,text=True,timeout=60)
                assert lab.returncode==0,lab.stderr
                assert "PASS exact desktop history purge" in lab.stdout
                print(lab.stdout.strip())
                capacity=json.loads(request("GET","/api/admin/history")[1])
            else:
                code,result=request("POST",purge_route+"/purge",{"confirmation":confirmed["confirmation"]})
                assert code == 200,(code,result)
                capacity=json.loads(result)
            assert capacity["history_used_bytes"]==before["history_used_bytes"]-confirmed["version"]["size_bytes"]
            assert capacity["total_records"]==before["total_records"]-1
            assert request("GET",purge_route+"/purge-preview")[0]==404
            assert request("POST",purge_route+"/purge",{"confirmation":confirmed["confirmation"]})[0]==404
            assert request("GET","/api/files/download/other.txt")[1]==b"dddd"
            assert request("GET","/api/files/download/doc.txt")[1]==b"aaaa"
            # Capacity returns and ordinary replacement can preserve its old
            # bytes. Free another explicit record so deletion can do the same.
            assert upload("other.txt",b"eeee")==200
            assert request("GET","/api/files/download/other.txt")[1]==b"eeee"
            assert request("DELETE","/api/files/other.txt")[0]==507
            page=json.loads(request("GET","/api/admin/history")[1])
            second="/api/admin/history/"+page["versions"][-1]["id"]
            p2=json.loads(request("GET",second+"/purge-preview")[1])
            assert request("POST",second+"/purge",{"confirmation":p2["confirmation"]})[0]==200
            assert request("DELETE","/api/files/other.txt")[0]==200
            assert request("GET","/api/files/download/other.txt")[0]==404
            assert request("GET","/api/files/download/doc.txt")[1]==b"aaaa"
            print("PASS admin-only explicit purge, stale/missing confirmation, restored overwrite/delete capacity, current archive untouched")
        with running():
            page=json.loads(request("GET","/api/admin/history")[1])
            records=[json.loads((d/"version.json").read_bytes()) for d in (state/"archive-history").iterdir()]
            # One intentionally tampered fixture may still be present; the
            # metadata size index remains consistent on restart.
            assert page["total_records"]==len(records)
            assert page["history_used_bytes"]==sum(v["size_bytes"] for v in records)
            assert request("GET","/api/files/download/doc.txt")[1]==b"aaaa"

if __name__ == "__main__":
    verify(str(pathlib.Path(sys.argv[1]).resolve()),str(pathlib.Path(sys.argv[2]).resolve()) if len(sys.argv)>2 else None)

