"""Static tests for release orchestration without building or starting a real artifact."""
import ast
import re
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).parent / ".github" / "workflows"


class WorkflowTests(unittest.TestCase):
    def setUp(self):
        self.build_text = (ROOT / "ci-build.yml").read_text()
        self.lab_text = (ROOT / "artifact-integration-lab.yml").read_text()
        self.build = yaml.load(self.build_text, Loader=yaml.BaseLoader)
        self.lab = yaml.load(self.lab_text, Loader=yaml.BaseLoader)

    def test_lab_is_manual_exact_candidate(self):
        self.assertEqual(set(self.lab["on"]), {"workflow_dispatch"})
        inputs = self.lab["on"]["workflow_dispatch"]["inputs"]
        self.assertEqual(set(inputs), {"build_run_id", "expected_sha"})
        for v in inputs.values():
            self.assertEqual(v["required"], "true")
            self.assertNotIn("default", v)
        self.assertNotIn("52674215062", self.lab_text)
        self.assertIn('git merge-base --is-ancestor "$EXPECTED_SHA" "$GITHUB_SHA"', self.lab_text)
        self.assertIn('git diff --exit-code --no-ext-diff --no-renames "$EXPECTED_SHA" "$GITHUB_SHA"', self.lab_text)
        self.assertIn("':(exclude).github/workflows/artifact-integration-lab.yml'", self.lab_text)
        self.assertIn("':(exclude)test_release_workflows.py'", self.lab_text)
        self.assertEqual(self.lab["jobs"]["verify-candidate"]["steps"][0]["with"]["fetch-depth"], "0")
        self.assertIn("artifact_manifest.py verify-run", self.lab_text)

    def test_every_artifact_job_depends_on_preflight_and_checks_bytes(self):
        for name, count in (("linux-server-smoke",1),("windows-client-smoke",1),("android-ui-smoke",3)):
            job = self.lab["jobs"][name]
            self.assertEqual(job["needs"], "verify-candidate")
            steps = job["steps"]
            downloads = [i for i,s in enumerate(steps) if s.get("uses","").startswith("actions/download-artifact@")]
            self.assertEqual(len(downloads),count + (1 if name == "windows-client-smoke" else 0))
            for i in downloads:
                self.assertEqual(steps[i]["with"]["run-id"], "${{ env.BUILD_RUN_ID }}")
            checks = [(i,s["run"]) for i,s in enumerate(steps) if "artifact_manifest.py verify " in s.get("run","")]
            self.assertTrue(checks and checks[0][0] > max(downloads))
            self.assertEqual(sum(v.count("artifact_manifest.py verify ") for _,v in checks), count)
            self.assertEqual(steps[0]["uses"],"actions/checkout@v4")
            self.assertEqual(steps[0]["with"]["ref"], "${{ inputs.expected_sha }}")

    def test_android_export_lab_uses_real_granted_recipient_and_nested_paths(self):
        steps = self.lab["jobs"]["android-ui-smoke"]["steps"]
        run = next(step["run"] for step in steps if step.get("name") == "Start AVD and test the already built APK")
        script = re.search(r"cat > android_smoke.py <<'PYTHON'\n(.*?)\nPYTHON", run, re.S).group(1)
        ast.parse(script)
        for required in (
            "lab-folder/nested-folder/", "合同 中文.txt",
            "nested file operation", "list save action", "preview save action",
            "/sdcard/Download/DocSync/", "verify_public_download",
            "recipient bytes differ", "saved_offline_after_revocation",
            "P2P_SAVE_OK", "P2P_PICK_OK", "打开文件",
            "('exec-out','cat',path)", "('shell','-T','cat -- '+shlex.quote(path))",
            "'physical_wechat_tested':False", "'legacy_saf_tested':False",
        ):
            self.assertIn(required, script)
        self.assertNotIn("text_is('已配对设备')", script)
        self.assertIn("text_contains('P2P 可信设备')", script)
        source = re.search(r'cat > "\$probe/ShareReceiver.java" <<\'JAVA\'\n(.*?)\nJAVA', run, re.S).group(1)
        for required in (
            "Intent.EXTRA_STREAM", "getClipData()", "FLAG_GRANT_READ_URI_PERMISSION",
            "com.local.p2p_doc_sync_mobile.shared-documents", "openInputStream(uri)",
            "OpenableColumns.DISPLAY_NAME", "MessageDigest.getInstance(\"SHA-256\")",
            "Intent.ACTION_VIEW", "Intent.ACTION_OPEN_DOCUMENT",
            "MediaStore.MediaColumns.RELATIVE_PATH", "MediaStore.MediaColumns.IS_PENDING",
            "listedSize == actualSize", "Download/DocSync/",
        ):
            self.assertIn(required, source)
        self.assertNotIn("flutter build", run)
        self.assertNotIn("P2P_ANDROID_KEYSTORE", run)
        self.assertIn("DocSync Lab Receiver", run)

    def test_build_inventory_before_upload_and_no_feature_autobuild(self):
        self.assertEqual(self.build["on"]["push"]["branches"], ["main","master"])
        for name, count in (("windows-build",1),("linux-server",1),("android-apk",2)):
            steps = self.build["jobs"][name]["steps"]
            uploads = [i for i,s in enumerate(steps) if s.get("uses","").startswith("actions/upload-artifact@")]
            manifest = [i for i,s in enumerate(steps) if "artifact_manifest.py create " in s.get("run","")]
            self.assertEqual(len(uploads),count + (1 if name in ("windows-build","android-apk") else 0))
            self.assertTrue(manifest and max(manifest)<min(uploads))
            for i in uploads:
                self.assertEqual(steps[i]["with"]["if-no-files-found"],"error")
                self.assertTrue(steps[i]["with"]["path"].startswith("dist/"))
        self.assertIn("cargo build --locked",self.build_text)
        self.assertIn('scripts/build-windows-installer.ps1',self.build_text)
        self.assertIn('scripts/sign-android-apks.sh',self.build_text)
        self.assertIn("mobile-app/pubspec.lock",self.build_text)
        self.assertIn("flutter pub get --enforce-lockfile",self.build_text)
        self.assertIn("flutter create --no-pub",self.build_text)
        self.assertIn("flutter build apk --no-pub",self.build_text)

    def test_android_scaffold_preserves_locked_application_and_checks_early(self):
        steps = self.build["jobs"]["android-apk"]["steps"]
        scaffold = next(s["run"] for s in steps if s.get("name") == "Generate Flutter Android scaffold")
        self.assertIn('mktemp -d "$RUNNER_TEMP/p2p-android-scaffold.', scaffold)
        self.assertIn('--project-name p2p_doc_sync_mobile "$scaffold"', scaffold)
        self.assertIn('cp -a "$scaffold/android" ./android', scaffold)
        self.assertIn("git diff --exit-code -- pubspec.yaml pubspec.lock lib test", scaffold)
        locked = next(i for i,s in enumerate(steps) if "flutter pub get --enforce-lockfile" in s.get("run",""))
        native = next(i for i,s in enumerate(steps) if "cargo ndk -t" in s.get("run",""))
        self.assertLess(locked, native)

    def test_product_release_only_after_protected_signing(self):
        publish=(ROOT/"publish-candidate.yml").read_text()
        flow=yaml.load(publish,Loader=yaml.BaseLoader)
        self.assertEqual(set(flow["on"]),{"workflow_dispatch"})
        self.assertEqual(flow["jobs"]["publish"]["environment"],"release-signing")
        self.assertIn('product_release.py assemble',publish)
        self.assertIn('--mode release',publish)
        self.assertNotIn('server-linux-x64.tar.gz',publish)
        self.assertNotIn('windows-x64.zip',publish)
        self.assertIn('actual_nsis_installer',publish)
        self.assertIn('$receiptAttempt -gt [int]$env:BUILD_ATTEMPT',self.lab_text)
        self.assertIn('$receiptAttempt -lt 1',self.lab_text)
        self.assertIn('$receipt.repository -ne $env:GITHUB_REPOSITORY',self.lab_text)
        self.assertIn('same_signature_reinstall',publish)
        self.assertIn('gh release edit "$RELEASE_TAG" --draft=false --latest',publish)
        self.assertIn('isDraft',publish)
        self.assertIn('sign_for_release',self.build["on"]["workflow_dispatch"]["inputs"])
        self.assertIn('release-signing',self.build["jobs"]["windows-build"]["environment"])
        self.assertIn('release-signing',self.build["jobs"]["android-apk"]["environment"])
        self.assertNotIn('contents: write',self.build_text)

    def test_exact_tauri_nsis_marker_is_only_allowed_transformation(self):
        import hashlib
        import json
        import os
        import tempfile
        from unittest.mock import patch
        code = next(
            match for job in self.lab["jobs"].values() for step in job["steps"]
            for match in re.findall(r"@'\n(.*?)\n'@ \|", step.get("run", ""), re.S)
            if "source_marker = b'__TAURI_BUNDLE_TYPE_VAR_UNK'" in match
        )
        marker = b"__TAURI_BUNDLE_TYPE_VAR_UNK"
        nsis = b"__TAURI_BUNDLE_TYPE_VAR_NSS"
        original = b"MZheader" + marker + b"body"
        installed = original.replace(marker, nsis)
        with tempfile.TemporaryDirectory() as tmp:
            cwd = Path.cwd()
            try:
                os.chdir(tmp)
                receipt_dir = Path("artifacts/installer")
                receipt_dir.mkdir(parents=True)
                original_path = Path(tmp) / "original.exe"
                installed_path = Path(tmp) / "installed.exe"
                original_path.write_bytes(original)
                (receipt_dir / "signing-receipt.json").write_text(json.dumps({
                    "client": {"size": len(original), "sha256": hashlib.sha256(original).hexdigest()}
                }))
                with patch.dict(os.environ, {
                    "P2P_LAB_ORIGINAL_PATH": str(original_path),
                    "P2P_LAB_INSTALLED_PATH": str(installed_path),
                }):
                    installed_path.write_bytes(installed)
                    exec(compile(code, "nsis-check", "exec"), {})
                    for corrupt in (original, installed + b"!", installed[:-1] + b"!"):
                        installed_path.write_bytes(corrupt)
                        with self.assertRaises(RuntimeError):
                            exec(compile(code, "nsis-check", "exec"), {})
            finally:
                os.chdir(cwd)

    def test_inline_python_syntax_and_current_android_navigation(self):
        count=0
        for workflow in (self.build,self.lab):
            for job in workflow["jobs"].values():
                for step in job["steps"]:
                    for script in re.findall(r"(?:<<'PY(?:THON)?'\n|@'\n)(.*?)(?:\nPY(?:THON)?(?:\n|$)|\n'@ \|)",step.get("run",""),re.S):
                        ast.parse(script)
                        count+=1
        self.assertEqual(count,6)
        self.assertIn("text_is('服务器存档')",self.lab_text)
        self.assertIn("text_is('连接存档服务')",self.lab_text)
        self.assertNotIn("text_contains('连接存档服务')",self.lab_text)
        self.assertIn("text_contains('P2P 可信设备')",self.lab_text)
        self.assertIn("text_is('我的')",self.lab_text)
        self.assertIn("设备授权无效或已撤销",self.lab_text)
        self.assertNotIn("text_is('文档库')",self.lab_text)
        self.assertNotIn("android-logcat",self.lab_text)
        self.assertNotIn("android-last-ui.xml",self.lab_text)


if __name__ == "__main__":
    unittest.main()
