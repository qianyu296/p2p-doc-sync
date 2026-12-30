#!/usr/bin/env python3
"""Real loopback integration test for the exact Dart upload helper and Linux server.
Usage after Flutter pub get: python3 tool/archive_upload_real_lab.py /path/archive-server /path/flutter/bin/cache/dart-sdk/bin/dart
Never outputs credentials, raw HTTP responses, URLs, or diagnostic stdout.
"""
import contextlib, hashlib, json, os, pathlib, secrets, socket, subprocess, sys, tempfile, time, urllib.error, urllib.request

APP = pathlib.Path(__file__).resolve().parents[1]
CHUNK = 4 * 1024 * 1024

def require(check, label):
    if not check:
        raise RuntimeError(label)

def run(server, dart):
    with tempfile.TemporaryDirectory(prefix='archive-upload-real-') as temp:
        root = pathlib.Path(temp)
        staging = root/'archive-upload'; staging.mkdir(mode=0o700)
        archive = root/'archive'
        state = root/'private-state'
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        url = f'http://127.0.0.1:{port}'
        master = secrets.token_hex(32)
        all_tokens = [master]
        server_env = dict(os.environ, ARCHIVE_AUTH_TOKEN=master,
            ARCHIVE_LISTEN_ADDR=f'127.0.0.1:{port}', ARCHIVE_STORAGE_DIR=str(archive),
            ARCHIVE_STATE_DIR=str(state), ARCHIVE_AUTO_CLEANUP='false', RUST_LOG='warn')
        def req(method, path, token=master, data=None):
            hdr = {'Authorization':f'Bearer {token}'}
            if data is not None:
                data = json.dumps(data).encode()
                hdr['Content-Type']='application/json'
            r=urllib.request.Request(url+path,data,headers=hdr,method=method)
            try:
                with urllib.request.urlopen(r, timeout=10) as response:
                    return response.status,response.read()
            except urllib.error.HTTPError as e:
                return e.code,e.read()
        def issue(label, read=True, upload=False):
            status, data = req('POST','/api/admin/devices',data={
                'label':label,'permissions':{'read':read,'upload':upload,'delete':False}})
            require(status==201,'issue independent device')
            value=json.loads(data)
            all_tokens.append(value['token'])
            return value
        def worker(mode, file, name, token, expected=0):
            env=dict(os.environ, TEST_ARCHIVE_URL=url, TEST_ARCHIVE_DEVICE_TOKEN=token)
            p=subprocess.run([str(dart),'--packages=.dart_tool/package_config.json',
                'tool/archive_upload_real_worker.dart',mode,str(file),name],cwd=APP,env=env,
                capture_output=True,text=True,timeout=100)
            require(not any(secret in (p.stdout+p.stderr) for secret in all_tokens),'credential emitted by Dart worker')
            if p.returncode != expected:
                # Worker output is deliberately safe but do not print raw runtime diagnostics.
                detail='unknown'
                try:
                    detail=json.loads(p.stdout).get('failure','unknown')
                except Exception: pass
                raise RuntimeError(f'worker mode {mode} expected {expected}, got {p.returncode}, category {detail}')
            if mode=='interrupt': return None
            if mode=='prepare' and expected==0:
                require(p.stdout.strip()=='prepared','prepare worker output')
                return None
            return json.loads(p.stdout)
        @contextlib.contextmanager
        def server_running():
            log=root/'server.log'
            with log.open('ab') as f:
                proc=subprocess.Popen([str(server)],cwd=root,env=server_env,stdout=f,stderr=f)
                try:
                    for _ in range(100):
                        if proc.poll() is not None: raise RuntimeError('server exited before health')
                        try:
                            if req('GET','/api/health')[0]==200: break
                        except OSError: pass
                        time.sleep(.1)
                    else: raise RuntimeError('server health check timed out')
                    yield
                finally:
                    if proc.poll() is None: proc.terminate()
                    try: proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        proc.kill(); proc.wait(timeout=5)
                    require(not any(s.encode() in log.read_bytes() for s in all_tokens),'synthetic token in server log')
        payload = bytes(range(256))*24576
        source = staging/'fixture.bin'; source.write_bytes(payload)
        different=staging/'different.bin'; different.write_bytes(b'different bytes')
        digest=hashlib.sha256(payload).hexdigest()
        name='folder/test-文档 #.bin'; interrupted='folder/interrupted.bin'; revoked='folder/revoked.bin'
        with server_running():
            reader=issue('reader') ; writer=issue('writer',upload=True)
            other=issue('independent writer',upload=True)
            require(len(set(all_tokens))==len(all_tokens),'credentials not unique')
            session=json.loads(req('GET','/api/session',writer['token'])[1])
            require(session['admin'] is False and session['permissions']['read'] and session['permissions']['upload']
                and session['device_id']==writer['device']['id'],'writer owner/permissions contract')
            print('PASS real independent device issue and session authorization',flush=True)
            for token in [reader['token'],master]:
                result=worker('prepare',source,name,token,20)
                require(result['failure']=='authorization','admin/reader must be rejected by helper')
            require(not (archive/name).exists(),'rejected credentials wrote public file')
            print('PASS actual read-only and administrator sessions rejected by helper',flush=True)
            receipt=worker('upload',source,name,writer['token'])
            require(receipt=={'size':len(payload),'digest':digest,'resumed':0,
                'confirmedByStart':False,'quotaPresent':True},'new upload receipt')
            require((archive/name).read_bytes()==payload,'new upload mismatch')
            print('PASS real 6 MiB new guarded upload, exact SHA-256 content and quota receipt',flush=True)
            receipt=worker('upload',source,name,writer['token'])
            require(receipt['confirmedByStart'] and receipt['resumed']==len(payload) and not receipt['quotaPresent'],
                'dedup receipt')
            result=worker('upload',different,name,writer['token'],20)
            require(result['failure']=='conflict' and not result['mayHaveCommitted'],'guarded conflict classification')
            require((archive/name).read_bytes()==payload,'conflict clobbered published file')
            print('PASS real identical-content dedup and guarded conflict preserve original',flush=True)
            worker('interrupt',source,interrupted,writer['token'],75)
            require(not (archive/interrupted).exists(),'partial unexpectedly published')
            sessions=list((state/'upload-resume').glob('*.part'))
            require(len(sessions)==1 and sessions[0].stat().st_size==CHUNK,'actual partial disk offset')
            print('PASS worker interrupted after 4194304 acknowledged bytes; no public partial',flush=True)
        with server_running():
            receipt=worker('resume',source,interrupted,writer['token'])
            require(receipt['resumed']==CHUNK and receipt['digest']==digest and not receipt['confirmedByStart'],
                'actual resumed offset after server restart')
            require((archive/interrupted).read_bytes()==payload,'resume final bytes')
            print('PASS actual worker and server restart resume at 4194304; exact final SHA-256',flush=True)
            worker('interrupt',source,revoked,other['token'],75)
            require(len(list((state/'upload-resume').glob('*.part')))==1,'revoked writer staging absent')
            require(req('DELETE','/api/admin/devices/'+other['device']['id'])[0]==204,'revoke device')
            result=worker('resume',source,revoked,other['token'],20)
            require(result['failure']=='authorization','revoked device helper classification')
            require(not (archive/revoked).exists(),'revoked partial became public')
            require(not list((state/'upload-resume').glob('*.part')),'revoked device private stage still present')
            require((archive/interrupted).read_bytes()==payload and (archive/name).read_bytes()==payload,'unrelated committed file damaged')
            require(req('GET','/api/session',writer['token'])[0]==200,'unrelated writer revoked')
            print('PASS real revoke after partial removes only revoked stage, rejects retry, committed files remain',flush=True)
if __name__=='__main__':
    run(pathlib.Path(sys.argv[1]).resolve(),pathlib.Path(sys.argv[2]).resolve())
