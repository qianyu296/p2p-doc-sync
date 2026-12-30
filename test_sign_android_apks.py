"""Shell orchestration fixture; real signature/badging checks remain on CI."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parent / "scripts/sign-android-apks.sh"


class AndroidSignScriptTests(unittest.TestCase):
    def run_fixture(self, bad_code=False, signer_count=1, mismatch=False, modern=False):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "scripts").mkdir()
            shutil.copyfile(SCRIPT, root / "scripts/sign-android-apks.sh")
            shutil.copyfile(SCRIPT.parent / "android_certificate_digest.py", root / "scripts/android_certificate_digest.py")
            (root / "product_release.py").write_text(
                'import sys\nfrom pathlib import Path\n'
                'if sys.argv[1] == "version": print("0.1.1+10002")\n'
                'else: Path("dist/android-signing/result").write_text("receipt")\n'
            )
            apk_dir = root / "mobile-app/build/app/outputs/flutter-apk"
            apk_dir.mkdir(parents=True)
            for abi in ("arm64-v8a", "x86_64"):
                (apk_dir / f"app-{abi}-release.apk").write_text(abi)
            sdk = root / "sdk"
            (sdk / "build-tools/37.0.0").mkdir(parents=True)
            bt = sdk / "build-tools/36.0.0"
            bt.mkdir()
            tools = root / "bin"
            tools.mkdir()
            def tool(p, code):
                p.write_text("#!/usr/bin/env python3\n" + code)
                p.chmod(0o755)
            tool(tools / "keytool",
                 'import sys\nfrom pathlib import Path\n'
                 'Path(sys.argv[sys.argv.index("-keystore")+1]).write_text("fixture key")\n')
            tool(bt / "aapt", "import os, sys\n"
                 "code = '12002' if os.getenv('BAD_CODE') == '1' else '10002'\n"
                 "print(\"package: name='com.local.p2p_doc_sync_mobile' versionName='0.1.1' versionCode='\" + code + \"'\")\n")
            tool(bt / "apksigner", "import os,sys,shutil\n"
                 "if sys.argv[1] == 'sign':\n"
                 "  shutil.copyfile(sys.argv[-1],sys.argv[sys.argv.index('--out')+1])\n"
                 "else:\n"
                 "  print('Number of signers: '+os.environ['SIGNERS'])\n"
                 "  for i in range(int(os.environ['SIGNERS'])):\n"
                 "    c = 'b' if os.getenv('MISMATCH') == '1' and 'x86_64.apk' in sys.argv[-1] else 'a'\n"
                 "    prefix = 'V3.0 Signer:' if os.getenv('MODERN') == '1' else f'Signer #{i+1}'\n"
                 "    print(prefix+' certificate SHA-256 digest: '+c*64)\n")
            env = dict(os.environ, PATH=f"{tools}:{os.environ['PATH']}",
                       P2P_SIGNING_MODE="test", RUNNER_TEMP=tmp, ANDROID_HOME=str(sdk),
                       BAD_CODE=str(int(bad_code)), SIGNERS=str(signer_count),
                       MISMATCH=str(int(mismatch)), MODERN=str(int(modern)))
            result = subprocess.run(["bash", str(root / "scripts/sign-android-apks.sh")],
                                    env=env, text=True, capture_output=True)
            receipt = (root / "dist/android-signing/result").is_file()
            safe_output = "\n".join(line for line in result.stdout.splitlines()
                                     if not line.startswith("::add-mask::"))
            return result.returncode, receipt, safe_output, result.stderr

    def test_skip_incomplete_newer_sdk_and_order_independent_badging(self):
        rc, receipt, output, _ = self.run_fixture()
        self.assertEqual(rc, 0)
        self.assertTrue(receipt)
        self.assertIn("using build-tools 36.0.0", output)

    def test_sdk_37_signer_format(self):
        rc, receipt, _, _ = self.run_fixture(modern=True)
        self.assertEqual(rc, 0)
        self.assertTrue(receipt)

    def test_reject_wrong_abi_version(self):
        rc, receipt, _, error = self.run_fixture(bad_code=True)
        self.assertNotEqual(rc, 0)
        self.assertFalse(receipt)
        self.assertIn("package/version does not match", error)

    def test_reject_multiple_signers_and_disagreeing_abi_certs(self):
        for kwargs in ({"signer_count": 2}, {"mismatch": True}):
            with self.subTest(kwargs=kwargs):
                rc, receipt, _, _ = self.run_fixture(**kwargs)
                self.assertNotEqual(rc, 0)
                self.assertFalse(receipt)


if __name__ == "__main__":
    unittest.main()
