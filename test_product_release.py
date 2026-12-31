import base64
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from zipfile import ZipFile

from artifact_manifest import create
from product_release import (REPO, SETUP, RECEIPT, ABIS, metadata, receipt_android,
                             receipt_windows, release_assets, verify_product,
                             product_version, verify_windows_signature, decode_minisign)

KEY=base64.b64encode(b"untrusted comment: example test public key\nPUBLIC\n").decode()
SIG=base64.b64encode(b"untrusted comment: signature\nSIG\ntrusted comment: timestamp:1\tfile:test.exe\tversion:0.1.1\nGLOBAL\n").decode()
CERT="a"*64


class ProductTest(unittest.TestCase):
    def setUp(self):
        t=tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.root=Path(t.name)/"build"
        self.root.mkdir()
        self.out=Path(t.name)/"output"
        self.identity=metadata(REPO,"b"*40,12,1,"0.1.1",10002,"release")
        windows=self.root/"windows-binaries"; windows.mkdir()
        for name in ("pc-client.exe","archive-server.exe"):
            (windows/name).write_bytes(b"MZ"+name.encode())
        create(windows,REPO,"b"*40,12,1,"windows-binaries")
        linux=self.root/"archive-server-linux"; linux.mkdir()
        (linux/"archive-server").write_bytes(b"\x7fELFtest")
        create(linux,REPO,"b"*40,12,1,"archive-server-linux")
        for abi in ABIS:
            folder=self.root/f"android-apk-{abi}"; folder.mkdir()
            (folder/"pubspec.lock").write_text("packages:\n  example: {}")
            with ZipFile(folder/f"app-{abi}-release.apk","w") as z:
                z.writestr("AndroidManifest.xml",b"x")
                z.writestr("classes.dex",b"x")
                for lib in ("libflutter.so","libapp.so","libmobile_core.so"):
                    arch={"arm64-v8a":183,"x86_64":62}[abi]
                    z.writestr(f"lib/{abi}/{lib}",b"\x7fELF\x02\x01"+b"\0"*12+arch.to_bytes(2,"little"))
            create(folder,REPO,"b"*40,12,1,f"android-apk-{abi}")
        inst=self.root/"windows-installer"; inst.mkdir()
        (inst/SETUP).write_bytes(b"MZsetup")
        (inst/(SETUP+".sig")).write_text(SIG)
        receipt_windows(inst,windows/"pc-client.exe",KEY,self.identity)
        signing=self.root/"android-signing"; signing.mkdir()
        receipt_android(signing,*(self.root/f"android-apk-{abi}"/f"app-{abi}-release.apk" for abi in ABIS),CERT,self.identity)

    def test_asset_schema_and_no_internal_binaries(self):
        with patch("product_release.subprocess_run") as run:
            release_assets(self.root,self.out,self.identity,KEY,CERT)
            run.assert_called_once()
        names={SETUP,"latest.json","android-update.json","artifact-manifests.zip","SHA256SUMS.txt"}|{f"p2p-doc-sync-android-{abi}.apk" for abi in ABIS}
        self.assertEqual({p.name for p in self.out.iterdir()},names)
        latest=json.loads((self.out/"latest.json").read_text())
        self.assertEqual(latest["platforms"]["windows-x86_64"]["signature"],SIG)
        self.assertTrue(latest["platforms"]["windows-x86_64"]["url"].endswith("/v0.1.1/"+SETUP))
        android=json.loads((self.out/"android-update.json").read_text())
        self.assertEqual(android["version_code"],10002)
        self.assertEqual(set(android["assets"]),set(ABIS))
        self.assertEqual(len((self.out/"SHA256SUMS.txt").read_text().splitlines()),len(names)-1)
        with ZipFile(self.out/"artifact-manifests.zip") as z:
            self.assertTrue(all(n.endswith(".json") for n in z.namelist()))

    def test_forbid_test_builds_and_wrong_identity(self):
        with self.assertRaises(ValueError):
            release_assets(self.root,self.out,{**self.identity,"signing_mode":"test"},KEY,CERT)
        with self.assertRaises(ValueError):
            verify_product(self.root,{**self.identity,"run_id":99},KEY,CERT)
        with self.assertRaises(ValueError):
            verify_product(self.root,self.identity,None,CERT)

    def test_reject_tampered_and_wrong_cert(self):
        with patch("product_release.subprocess_run"):
            with self.assertRaises(ValueError):
                verify_product(self.root,self.identity,KEY,"f"*64)
            # Modifying installer bytes after assembly receipt is rejected first.
            (self.root/"windows-installer"/SETUP).write_bytes(b"MZbad!!")
            with self.assertRaises(ValueError):
                verify_product(self.root,self.identity,KEY,CERT)

    def test_signature_version_bound(self):
        setup=self.root/"windows-installer"/SETUP
        with patch("product_release.subprocess_run") as run:
            with self.assertRaises(ValueError):
                verify_windows_signature(setup,SIG,KEY,"0.1.2")
            run.assert_not_called()
        with self.assertRaises(ValueError):
            decode_minisign(base64.b64encode(b"not a minisign key").decode())

    def test_version_agreement(self):
        self.assertEqual(product_version("."),("0.1.1",10002))


if __name__=="__main__":
    unittest.main()
