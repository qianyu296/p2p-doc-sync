#!/usr/bin/env python3
"""Verify overlay generation is scoped, non-exported and preserves app identity."""
import re
import shutil
import subprocess
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

APP = Path(__file__).resolve().parent
NS = "{http://schemas.android.com/apk/res/android}"


class UpdateOverlayTest(unittest.TestCase):
    def test_overlay_preserves_scaffold_and_is_idempotent(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copyfile(APP / "install_android_update_overlay.py", root / "install_android_update_overlay.py")
            shutil.copyfile(APP / "pubspec.yaml", root / "pubspec.yaml")
            shutil.copytree(APP / "android-overlay", root / "android-overlay")
            android = root / "android"
            main = android / "app/src/main"
            native = main / "kotlin/com/local/p2p_doc_sync_mobile/MainActivity.kt"
            native.parent.mkdir(parents=True)
            native.write_text("package com.local.p2p_doc_sync_mobile\nclass MainActivity {}\n")
            properties = android / "gradle.properties"
            properties.write_text("android.useAndroidX=true\n")
            manifest = main / "AndroidManifest.xml"
            manifest.write_text("""<manifest xmlns:android="http://schemas.android.com/apk/res/android">
            <uses-permission android:name="android.permission.CAMERA"/>
            <application android:allowBackup="false" android:usesCleartextTraffic="false"
              android:networkSecurityConfig="@xml/p2p_network_security_config">
                <activity android:name=".MainActivity" android:exported="true">
                    <intent-filter>
                        <action android:name="android.intent.action.MAIN"/>
                        <category android:name="android.intent.category.LAUNCHER"/>
                    </intent-filter>
                </activity>
                <provider android:name="com.example.OtherFileProvider" android:authorities="other"/>
            </application>
            </manifest>""")
            command = ["python3", str(root / "install_android_update_overlay.py")]
            subprocess.run(command, check=True)
            subprocess.run(command, check=True)
            out = ET.parse(manifest).getroot()
            expected_code = re.search(r"^version:\s*[0-9]+\.[0-9]+\.[0-9]+\+([0-9]+)\s*$",
                                      (APP / "pubspec.yaml").read_text(), re.MULTILINE).group(1)
            self.assertEqual(out.attrib[NS + "versionCode"], expected_code)
            self.assertGreaterEqual(int(expected_code), 10002)
            permissions = [e.attrib[NS + "name"] for e in out.findall("uses-permission")]
            self.assertEqual(permissions.count("android.permission.REQUEST_INSTALL_PACKAGES"), 1)
            self.assertIn("android.permission.CAMERA", permissions)
            app = out.find("application")
            self.assertEqual(app.attrib[NS + "allowBackup"], "false")
            self.assertEqual(app.attrib[NS + "usesCleartextTraffic"], "false")
            self.assertEqual(app.attrib[NS + "networkSecurityConfig"], "@xml/p2p_network_security_config")
            self.assertEqual(app.find("activity").attrib[NS + "name"], ".MainActivity")
            activity = app.find("activity")
            self.assertEqual(activity.attrib[NS + "exported"], "true")
            self.assertEqual(activity.attrib[NS + "launchMode"], "singleTop")
            filters = activity.findall("intent-filter")
            self.assertEqual(len(filters), 3)
            actions = [[a.attrib[NS + "name"] for a in item.findall("action")] for item in filters]
            self.assertIn(["android.intent.action.MAIN"], actions)
            for name in ("android.intent.action.SEND", "android.intent.action.SEND_MULTIPLE"):
                item = filters[actions.index([name])]
                self.assertEqual([a.attrib[NS + "name"] for a in item.findall("category")],
                                 ["android.intent.category.DEFAULT"])
                self.assertEqual([a.attrib for a in item.findall("data")], [{NS + "mimeType": "*/*"}])
                self.assertEqual(len(item), 3)
            self.assertEqual(len(app.findall("activity")), 1)
            inbound_code = (native.parent / "InboundDocuments.kt").read_text()
            inbound_store = (native.parent / "InboundDocumentStore.kt").read_text()
            inbound_policy = (native.parent / "InboundDocumentPolicy.kt").read_text()
            for required in ["Intent.ACTION_OPEN_DOCUMENT", "Intent.CATEGORY_OPENABLE",
                             "Intent.FLAG_GRANT_READ_URI_PERMISSION", "inboundChanged", "claimBatch",
                             "discardPending", "deleteClaimed", "cancelImport"]:
                self.assertIn(required, inbound_code)
            for required in ["Intent.ACTION_SEND", "Intent.ACTION_SEND_MULTIPLE",
                             "Intent.EXTRA_STREAM", "checkUriPermission", 'uri.scheme != "content"',
                             'noBackupFilesDir', '"archive-upload"', 'building.renameTo(ready)',
                             'record.dir.renameTo(it)', 'control.publish', 'openAssetFileDescriptor(uri, "r"']:
                self.assertIn(required, inbound_store)
            self.assertNotIn("takePersistableUriPermission", inbound_store)
            self.assertNotIn("contentResolver.delete(", inbound_store)
            self.assertNotIn("OpenableColumns.SIZE", inbound_store)
            self.assertNotIn("ACTION_VIEW", inbound_code)
            self.assertIn("MAX_STAGE_BYTES", inbound_policy)
            self.assertIn("byteLimit - size", inbound_policy)
            self.assertIn("MessageDigest.getInstance", inbound_policy)
            for permission in ("android.permission.READ_MEDIA_IMAGES", "android.permission.READ_MEDIA_VIDEO",
                               "android.permission.READ_MEDIA_AUDIO"):
                self.assertNotIn(permission, permissions)
            providers = app.findall("provider")
            self.assertEqual(len(providers), 3)
            provider = next(p for p in providers if p.attrib[NS + "authorities"] == "${applicationId}.update-files")
            self.assertEqual(provider.attrib[NS + "exported"], "false")
            self.assertEqual(provider.attrib[NS + "grantUriPermissions"], "true")
            xml = ET.parse(main / "res/xml/p2p_update_paths.xml").getroot()
            self.assertEqual([(x.tag, x.attrib["path"]) for x in xml], [("cache-path", "app-updates/")])
            self.assertNotIn("android.permission.MANAGE_EXTERNAL_STORAGE", permissions)
            self.assertNotIn("android.permission.WRITE_EXTERNAL_STORAGE", permissions)
            self.assertNotIn("android.permission.READ_EXTERNAL_STORAGE", permissions)
            share = next(p for p in providers if p.attrib[NS + "authorities"] == "${applicationId}.shared-documents")
            self.assertEqual(share.attrib[NS + "exported"], "false")
            self.assertEqual(share.attrib[NS + "grantUriPermissions"], "true")
            share_xml = ET.parse(main / "res/xml/p2p_document_share_paths.xml").getroot()
            self.assertEqual([(x.tag, x.attrib["path"]) for x in share_xml], [("cache-path", "doc-sync-share/")])
            document_code = (native.parent / "DocumentActions.kt").read_text()
            for important in ["Intent.ACTION_SEND", "Intent.EXTRA_STREAM", "ClipData.newUri", "FLAG_GRANT_READ_URI_PERMISSION", "MediaStore.MediaColumns.IS_PENDING, 1", "MediaStore.MediaColumns.IS_PENDING, 0", "Intent.ACTION_CREATE_DOCUMENT", "copyAndVerify", 'startsWith("p2p-preview-")', "actual != expected", "renameTo(shared)"]:
                self.assertIn(important, document_code)
            self.assertIn("android.useAndroidX=true", properties.read_text())
            self.assertEqual(properties.read_text().count("force-version-code-ignoring-abi=true"), 1)
            code = native.read_text()
            for required in ["inbound.install(", "inbound.acceptShare(original)", "inbound.acceptShare(intent)",
                             "inbound.onActivityResult", "handledInboundShare", "super.onNewIntent(clean)"]:
                self.assertIn(required, code)
            self.assertIn("signerDigests(candidate) != signerDigests(current)", code)
            self.assertIn("candidate.packageName != packageName", code)
            self.assertIn("code <= versionCode(current)", code)
            self.assertIn("hex(digest.digest()) != hash", code)
            self.assertIn("packageManager.canRequestPackageInstalls()", code)
            self.assertNotIn("ACTION_DELETE", code)
            # Existing unexpected exported SEND/URL handling is not silently
            # replaced or widened. Fail closed for a changed scaffold.
            bad = ET.SubElement(activity, "intent-filter")
            ET.SubElement(bad, "action", {NS + "name": "android.intent.action.SEND"})
            ET.SubElement(bad, "category", {NS + "name": "android.intent.category.BROWSABLE"})
            ET.SubElement(bad, "data", {NS + "scheme": "https"})
            ET.ElementTree(out).write(manifest, encoding="utf-8", xml_declaration=True)
            reject = subprocess.run(command, capture_output=True, text=True)
            self.assertNotEqual(reject.returncode, 0)
            self.assertIn("Unexpected existing incoming share filter", reject.stderr)


if __name__ == "__main__":
    unittest.main()
