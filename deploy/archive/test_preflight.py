"""Deployment checks: no real server, credentials, or network destinations."""
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


HERE = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("archive_preflight", HERE / "preflight.py")
preflight = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(preflight)
# Synthetic test fixture, never suitable for production.
TEST_TOKEN = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijklmnopqrstuvwxyz_abc"


class DeployTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.source = self.root / "checkout"
        for path in [self.source, self.root / 'archive', self.root / 'state']:
            path.mkdir(mode=0o700)
        self.env = {
            "ARCHIVE_LISTEN_ADDR": "127.0.0.1:8080",
            "ARCHIVE_AUTH_TOKEN": TEST_TOKEN,
            "ARCHIVE_STORAGE_DIR": str(self.root / "archive"),
            "ARCHIVE_STATE_DIR": str(self.root / "state"),
        }

    def test_valid_env(self):
        preflight.validate_env(self.env, self.source)
        self.env["ARCHIVE_LISTEN_ADDR"] = "[::1]:8443"
        self.env["ARCHIVE_HISTORY_BYTES"] = "10737418240"
        preflight.validate_env(self.env, self.source)

    def test_loopback_only(self):
        for address in ["0.0.0.0:8080", "192.168.1.2:8080", "[::]:8080", "[::ffff:127.0.0.1]:8080", "localhost:8080", "127.0.0.1:0", "127.0.0.1:65536"]:
            with self.subTest(address=address), self.assertRaises(preflight.CheckError):
                preflight.validate_env({**self.env, "ARCHIVE_LISTEN_ADDR": address}, self.source)

    def test_token_never_returned(self):
        bad = "this-must-not-appear-in-logs"
        with self.assertRaises(preflight.CheckError) as caught:
            preflight.validate_env({**self.env, "ARCHIVE_AUTH_TOKEN": bad}, self.source)
        self.assertNotIn(bad, str(caught.exception))

    def test_unsafe_paths(self):
        for child in [self.root / "archive" / "state", self.source / "state"]:
            child.mkdir(mode=0o700)
            with self.subTest(child=child), self.assertRaises(preflight.CheckError):
                preflight.validate_env({**self.env, "ARCHIVE_STATE_DIR": str(child)}, self.source)
        for v in [self.env["ARCHIVE_STORAGE_DIR"], "relative/state"]:
            with self.subTest(value=v), self.assertRaises(preflight.CheckError):
                preflight.validate_env({**self.env, "ARCHIVE_STATE_DIR": v}, self.source)
        link = self.root / "link"
        link.symlink_to(self.root / "state", target_is_directory=True)
        with self.assertRaises(preflight.CheckError):
            preflight.validate_env({**self.env, "ARCHIVE_STATE_DIR": str(link)}, self.source)
        (self.root / "state").chmod(0o755)
        with self.assertRaises(preflight.CheckError):
            preflight.validate_env(self.env, self.source)

    def test_bad_history_limit(self):
        for value in ("0", "-1", "18446744073709551616", "10GiB"):
            with self.subTest(value=value), self.assertRaises(preflight.CheckError):
                preflight.validate_env({**self.env, "ARCHIVE_HISTORY_BYTES": value}, self.source)

    def test_probe_origin(self):
        for value in ["http://127.0.0.1:8080", "http://[::1]:8080", "https://203.0.113.10:8443", "https://archive.example.com/"]:
            self.assertEqual(preflight.origin(value), value.rstrip('/'))
        for value in ["http://203.0.113.10:8080", "http://localhost", "https://user:secret@archive.example.com", "https://archive.example.com/path", "https://archive.example.com/?secret=yes", "https://archive.example.com:0", "https://archive.example.com#fragment"]:
            with self.subTest(value=value), self.assertRaises(preflight.CheckError):
                preflight.origin(value)

    def test_run_entry_executes_local_binary_only_after_preflight(self):
        # Replicate the checked-in layout with a harmless stub at the expected
        # locally-built path. Exercising the entrypoint verifies environment
        # handling and exec, not compilation of the actual Rust service.
        target = self.source / "deploy" / "archive"
        target.mkdir(parents=True)
        for name in ("run-source.sh", "preflight.py", "build-source.sh"):
            shutil.copy2(HERE / name, target / name)
        run = target / "run-source.sh"
        actual_env = {**os.environ, **self.env}
        proc = subprocess.run(["sh", str(run)], env=actual_env, capture_output=True, text=True)
        self.assertEqual(proc.returncode, 2)
        self.assertIn("Local archive binary missing", proc.stderr)
        binary = self.source / "target" / "release" / "archive-server"
        binary.parent.mkdir(parents=True)
        binary.write_text("#!/bin/sh\nprintf 'STUB LOCAL BINARY STARTED\\n'\n", encoding="utf-8")
        binary.chmod(0o755)
        proc = subprocess.run(["sh", str(run)], env=actual_env, capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("STUB LOCAL BINARY STARTED", proc.stdout)
        proc = subprocess.run(["sh", str(run)], env={**actual_env, "ARCHIVE_LISTEN_ADDR": "0.0.0.0:8080"}, capture_output=True, text=True)
        self.assertEqual(proc.returncode, 2)
        self.assertNotIn("STUB LOCAL BINARY STARTED", proc.stdout)
        self.assertNotIn(TEST_TOKEN, proc.stdout + proc.stderr)

    def test_build_entry_blocks_secrets_and_binds_lockfile(self):
        # Mock cargo locally; no toolchain/dependency fetch and no real secret.
        target = self.source / "deploy" / "archive"
        target.mkdir(parents=True)
        shutil.copy2(HERE / 'build-source.sh', target / 'build-source.sh')
        mockbin = self.root / 'bin'
        mockbin.mkdir()
        cargo = mockbin / 'cargo'
        cargo.write_text("#!/bin/sh\nprintf '%s\\n' \"$@\"\n", encoding="utf-8")
        cargo.chmod(0o755)
        env = dict(os.environ)
        env.pop("ARCHIVE_AUTH_TOKEN", None)
        env["PATH"] = str(mockbin) + os.pathsep + env["PATH"]
        proc = subprocess.run(["sh", str(target / 'build-source.sh')], env=env, capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(proc.stdout.splitlines(), ['build', '--manifest-path', str(self.source / 'Cargo.toml'), '--target-dir', str(self.source / 'target'), '--locked', '--release', '-p', 'archive-server'])
        proc = subprocess.run(["sh", str(target / 'build-source.sh')], env={**env, "ARCHIVE_AUTH_TOKEN": TEST_TOKEN}, capture_output=True, text=True)
        self.assertEqual(proc.returncode, 2)
        self.assertEqual(proc.stdout, '')
        self.assertNotIn(TEST_TOKEN, proc.stderr)

    def test_probe_requires_401_and_never_follows_redirect(self):
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                self.server.paths.append(self.path)
                if self.path == '/api/health':
                    self.send_response(200)
                    self.end_headers()
                    self.wfile.write(b'{"status":"ok"}')
                elif self.path == '/api/session':
                    self.send_response(self.server.session_status)
                    if self.server.session_status == 302:
                        self.send_header('Location', '/should-not-follow')
                    self.end_headers()
                else:
                    self.send_response(401)
                    self.end_headers()
            def log_message(self, *args):
                pass
        try:
            server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        except OSError as exc:
            self.skipTest(f'Loopback HTTP unavailable: {exc}')
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        server.paths = []
        server.session_status = 401
        url = f'http://127.0.0.1:{server.server_port}'
        preflight.smoke(url)
        self.assertEqual(server.paths, ['/api/health', '/api/session'])
        for response in (200, 302):
            server.paths = []
            server.session_status = response
            with self.subTest(response=response), self.assertRaises(preflight.CheckError):
                preflight.smoke(url)
            self.assertEqual(server.paths, ['/api/health', '/api/session'])


if __name__ == '__main__':
    unittest.main()
