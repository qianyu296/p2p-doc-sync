#!/usr/bin/env python3
"""Install checked-in updater, document export and inbound-share overlay into the generated Android scaffold.
Run from any working directory, after the existing manifest/network-security CI patch.
"""
from pathlib import Path
import re
import shutil
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parent
ANDROID = ROOT / "android"
OVERLAY = ROOT / "android-overlay"
NS = "http://schemas.android.com/apk/res/android"
ET.register_namespace("android", NS)
attr = lambda x: f"{{{NS}}}{x}"


def install() -> None:
    manifest_path = ANDROID / "app/src/main/AndroidManifest.xml"
    if not manifest_path.is_file():
        raise RuntimeError("Generate the Android scaffold before applying the update overlay")
    # Fail closed if the scaffold's package/class changes unexpectedly.
    expected_activity = ANDROID / "app/src/main/kotlin/com/local/p2p_doc_sync_mobile/MainActivity.kt"
    if not expected_activity.is_file() or "package com.local.p2p_doc_sync_mobile" not in expected_activity.read_text():
        raise RuntimeError("Android scaffold package does not match existing mobile app identity")
    tree = ET.parse(manifest_path)
    root = tree.getroot()
    if root.tag != "manifest":
        raise RuntimeError("Unexpected Android manifest")
    # Flutter 3.50.4 otherwise adds 2000/4000 to split APK versionCodes.
    # Keep a shared monotonically increasing sideload version code, above all
    # prior test-build split codes (2001/4001). Verify the produced APK in CI.
    match = re.search(r"^version:\s*[0-9]+\.[0-9]+\.[0-9]+\+([0-9]+)\s*$",
                      (ROOT / "pubspec.yaml").read_text(), re.MULTILINE)
    if match is None or not 10002 <= int(match.group(1)) <= 2100000000:
        raise RuntimeError("Invalid production build code in pubspec.yaml")
    root.set(attr("versionCode"), match.group(1))
    properties = ANDROID / "gradle.properties"
    if not properties.is_file():
        raise RuntimeError("Missing generated Android Gradle properties")
    content = properties.read_text(encoding="utf-8")
    content = re.sub(r"^\s*force-version-code-ignoring-abi\s*=.*$", "", content,
                     flags=re.MULTILINE)
    properties.write_text(content.rstrip() + "\nforce-version-code-ignoring-abi=true\n",
                          encoding="utf-8")
    permission = "android.permission.REQUEST_INSTALL_PACKAGES"
    if not any(e.get(attr("name")) == permission for e in root.findall("uses-permission")):
        root.insert(0, ET.Element("uses-permission", {attr("name"): permission}))
    application = root.find("application")
    if application is None:
        raise RuntimeError("Missing Android application element")
    authority = "${applicationId}.update-files"
    existing = next((e for e in application.findall("provider") if e.get(attr("authorities")) == authority), None)
    if existing is not None:
        application.remove(existing)
    provider = ET.SubElement(application, "provider", {
        attr("name"): "com.local.p2p_doc_sync_mobile.UpdateFileProvider",
        attr("authorities"): authority,
        attr("exported"): "false",
        attr("grantUriPermissions"): "true",
    })
    ET.SubElement(provider, "meta-data", {
        attr("name"): "android.support.FILE_PROVIDER_PATHS",
        attr("resource"): "@xml/p2p_update_paths",
    })
    # Documents are exposed through a distinct, narrow provider; neither
    # preview/resume caches nor APKs are ever in this provider's scope.
    share_authority = "${applicationId}.shared-documents"
    for e in application.findall("provider"):
        if e.get(attr("authorities")) == share_authority:
            application.remove(e)
    share = ET.SubElement(application, "provider", {
        attr("name"): "com.local.p2p_doc_sync_mobile.DocumentShareProvider",
        attr("authorities"): share_authority,
        attr("exported"): "false",
        attr("grantUriPermissions"): "true",
    })
    ET.SubElement(share, "meta-data", {
        attr("name"): "android.support.FILE_PROVIDER_PATHS",
        attr("resource"): "@xml/p2p_document_share_paths",
    })
    # Only the existing, exported launcher Activity receives attachment shares.
    # Preserve its MAIN/LAUNCHER and other unrelated filters. No VIEW, URL
    # handling, storage permissions or extra exported providers are added.
    activities = [
        a for a in application.findall("activity")
        if a.get(attr("name")) in (".MainActivity", "com.local.p2p_doc_sync_mobile.MainActivity")
    ]
    if len(activities) != 1 or activities[0].get(attr("exported")) != "true":
        raise RuntimeError("Expected one exported Flutter MainActivity")
    activity = activities[0]
    if activity.get(attr("launchMode")) not in (None, "singleTop"):
        raise RuntimeError("Unexpected MainActivity launch mode")
    activity.set(attr("launchMode"), "singleTop")
    send_actions = ("android.intent.action.SEND", "android.intent.action.SEND_MULTIPLE")
    for item in list(activity.findall("intent-filter")):
        actions = [a.get(attr("name")) for a in item.findall("action")]
        if not any(name in send_actions for name in actions):
            continue
        # Remove only our exact old filter on repeated overlay application.
        categories = [a.get(attr("name")) for a in item.findall("category")]
        data = item.findall("data")
        if (len(actions) != 1 or actions[0] not in send_actions
                or categories != ["android.intent.category.DEFAULT"]
                or len(data) != 1 or data[0].attrib != {attr("mimeType"): "*/*"}
                or len(item) != 3 or item.attrib):
            raise RuntimeError("Unexpected existing incoming share filter")
        activity.remove(item)
    for name in send_actions:
        item = ET.SubElement(activity, "intent-filter")
        ET.SubElement(item, "action", {attr("name"): name})
        ET.SubElement(item, "category", {attr("name"): "android.intent.category.DEFAULT"})
        ET.SubElement(item, "data", {attr("mimeType"): "*/*"})
    # FileProvider authorities are separate from the open_filex plugin's provider.
    ET.indent(tree, space="    ")
    tree.write(manifest_path, encoding="utf-8", xml_declaration=True)
    for src in OVERLAY.rglob("*"):
        if src.is_file():
            dst = ANDROID / src.relative_to(OVERLAY)
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src, dst)


if __name__ == "__main__":
    install()
