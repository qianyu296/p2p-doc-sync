import json
import tempfile
import unittest
from pathlib import Path
from zipfile import ZipFile

from artifact_manifest import MANIFEST, create, verify, verify_run

REPO, SHA, RUN, ATTEMPT = "example/doc-sync", "a" * 40, 111, 2


class ManifestTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.kind = "windows-binaries"
        for name in ("pc-client.exe", "archive-server.exe"):
            (self.root / name).write_bytes(b"MZ\x00\x00" + name.encode())

    def create(self):
        return create(self.root, REPO, SHA, RUN, ATTEMPT, self.kind)

    def verify(self, sha=SHA, run=RUN, attempt=ATTEMPT):
        return verify(self.root, REPO, sha, run, attempt, self.kind)

    def test_exact_inventory_and_digest(self):
        expected = self.create()
        self.assertEqual(self.verify(), expected)
        self.assertEqual(self.verify(attempt=3), expected)

    def test_reject_wrong_commit_run_and_future_attempt(self):
        self.create()
        for args in ({"sha": "b" * 40}, {"run": 112}, {"attempt": 1}):
            with self.assertRaises(ValueError):
                self.verify(**args)

    def test_reject_tampered_same_length_file(self):
        self.create()
        p = self.root / "pc-client.exe"
        p.write_bytes(p.read_bytes()[:-1] + b"z")
        with self.assertRaises(ValueError):
            self.verify()

    def test_reject_missing_unexpected_and_forged_manifest(self):
        self.create()
        p = self.root / "pc-client.exe"
        saved = p.read_bytes()
        p.unlink()
        with self.assertRaises(ValueError):
            self.verify()
        p.write_bytes(saved)
        extra = self.root / "unexpected.exe"
        extra.write_bytes(b"MZ")
        with self.assertRaises(ValueError):
            self.verify()
        extra.unlink()
        manifest = self.root / MANIFEST
        data = json.loads(manifest.read_text())
        data["files"][0]["sha256"] = "0" * 64
        manifest.write_text(json.dumps(data))
        with self.assertRaises(ValueError):
            self.verify()

    def test_android_abi_and_missing_lib(self):
        for p in self.root.iterdir():
            p.unlink()
        self.kind = "android-apk-arm64-v8a"
        (self.root / "pubspec.lock").write_text("packages:\n  test: {}\n")
        app = self.root / "app-arm64-v8a-release.apk"
        def apk(abi, complete, machine=None):
            with ZipFile(app, "w") as z:
                z.writestr("AndroidManifest.xml", b"manifest")
                z.writestr("classes.dex", b"dex")
                for lib in ("libflutter.so", "libapp.so") + (("libmobile_core.so",) if complete else ()):
                    arch = machine or {"arm64-v8a":183,"x86_64":62}[abi]
                    z.writestr(f"lib/{abi}/{lib}", b"\x7fELF\x02\x01"+b"\x00"*12+arch.to_bytes(2,"little"))
        apk("x86_64", True)
        with self.assertRaises(ValueError):
            self.create()
        apk("arm64-v8a", False)
        with self.assertRaises(ValueError):
            self.create()
        apk("arm64-v8a", True, machine=62)
        with self.assertRaises(ValueError):
            self.create()
        apk("arm64-v8a", True)
        self.assertEqual(self.create(), self.verify())

    def test_authoritative_workflow_metadata(self):
        payload = dict(id=RUN, head_sha=SHA, status="completed", conclusion="success",
                       path=".github/workflows/ci-build.yml", repository={"full_name": REPO},
                       head_repository={"full_name": REPO}, run_attempt=2)
        self.assertEqual(verify_run(payload, REPO, SHA, RUN), 2)
        for key, bad in (("id", 99), ("head_sha", "b"*40), ("status", "in_progress"),
                         ("conclusion", "failure"), ("path", ".github/workflows/other.yml"),
                         ("head_repository", {"full_name":"fork/project"}), ("run_attempt", 0)):
            with self.subTest(key=key), self.assertRaises(ValueError):
                verify_run({**payload, key: bad}, REPO, SHA, RUN)


if __name__ == "__main__":
    unittest.main()
