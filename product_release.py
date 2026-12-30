"""Strict product distribution manifests; server binaries stay internal.

This module never handles private signing keys or contacts GitHub. A successful
CI receipt binds signed files to the exact Build & Verify run and source. The
public-signature verification itself is performed by minisign in the publish
workflow, and Android APK certificates are independently checked by apksigner.
"""
import argparse
import base64
import hashlib
import json
import re
import shutil
import tempfile
from pathlib import Path
from subprocess import run as subprocess_run
from zipfile import ZIP_DEFLATED, ZipFile

from artifact_manifest import EXPECTED, MANIFEST, digest, regular, require, verify

REPO = "qianyu296/p2p-doc-sync"
SETUP = "p2p-doc-sync-windows-x64-setup.exe"
ABIS = ("arm64-v8a", "x86_64")
RECEIPT = "signing-receipt.json"
ANDROID_ID = "com.local.p2p_doc_sync_mobile"


def write_json(path, data):
    Path(path).write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def read_json(path):
    regular(path)
    require(path.stat().st_size < 65536, "receipt too large")
    return json.loads(path.read_text(encoding="utf-8"))


def hex64(value):
    return isinstance(value, str) and re.fullmatch("[a-f0-9]{64}", value) is not None


def product_version(root):
    root = Path(root)
    cargo = re.search(r'(?m)^version\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"$', (root/"Cargo.toml").read_text())
    pc = json.loads((root/"pc-client/package.json").read_text())["version"]
    tauri = json.loads((root/"pc-client/src-tauri/tauri.conf.json").read_text())["version"]
    android = re.search(r"(?m)^version:\s*([0-9]+\.[0-9]+\.[0-9]+)\+([1-9][0-9]*)$", (root/"mobile-app/pubspec.yaml").read_text())
    require(cargo and android and cargo[1] == pc == tauri == android[1], "platform versions disagree")
    code = int(android[2])
    require(10002 <= code <= 2100000000, "Android versionCode must be monotonic after legacy ABI splits")
    return pc, code


def metadata(repo, sha, run, attempt, version, code, mode):
    require(repo == REPO and re.fullmatch("[0-9a-f]{40}", sha), "repository/commit mismatch")
    require(type(run) is int and run > 0 and type(attempt) is int and attempt > 0, "run identity invalid")
    require(mode in ("test", "release") and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version), "mode/version invalid")
    require(type(code) is int and 10002 <= code <= 2100000000, "Android version code invalid")
    return dict(schema=1, repository=repo, commit=sha, run_id=run, run_attempt=attempt,
                version=version, version_code=code, signing_mode=mode)


def file_record(path):
    regular(path)
    return {"name": path.name, "sha256": digest(path), "size": path.stat().st_size}


def decode_minisign(value):
    """Tauri .pub and .sig are base64-wrapped minisign text."""
    require(isinstance(value, str) and 0 < len(value) < 16384, "signature/key missing")
    text = base64.b64decode(value.strip(), validate=True)
    require(text.startswith(b"untrusted comment: "), "invalid minisign encoding")
    return text


def verify_windows_signature(setup, signature, public_key, version, minisign="minisign"):
    sig = decode_minisign(signature)
    pub = decode_minisign(public_key)
    trusted = [line for line in sig.splitlines() if line.startswith(b"trusted comment: ")]
    require(len(trusted) == 1 and re.search(rb"(?:^|\s)version:" + re.escape(version.encode()) + rb"(?:\s|$)", trusted[0]),
            "signature must bind exact app version")
    with tempfile.TemporaryDirectory() as temp:
        tmp = Path(temp)
        (tmp/"key.pub").write_bytes(pub)
        (tmp/"artifact.sig").write_bytes(sig)
        subprocess_run([minisign, "-Vm", str(setup.resolve()), "-p", str(tmp/"key.pub"),
                        "-x", str(tmp/"artifact.sig")], check=True, capture_output=True)
    return hashlib.sha256(pub).hexdigest()


def receipt_windows(directory, client, public_key, identity):
    folder = Path(directory)
    setup, sig = folder/SETUP, folder/(SETUP+".sig")
    require(set(p.name for p in folder.iterdir()) == {SETUP, SETUP+".sig"}, "unexpected installer files")
    with setup.open("rb") as stream:
        require(stream.read(2) == b"MZ", "not a Windows installer")
    key_hash = hashlib.sha256(decode_minisign(public_key)).hexdigest()
    receipt = {**identity, "installer": file_record(setup), "signature": file_record(sig),
               "client": file_record(Path(client)), "update_key_sha256": key_hash}
    write_json(folder/RECEIPT, receipt)
    return receipt


def receipt_android(directory, arm, x64, cert, identity):
    require(hex64(cert), "invalid Android signing certificate SHA-256")
    folder = Path(directory)
    require(not list(folder.iterdir()), "Android receipt folder must be empty")
    receipt = {**identity, "package": ANDROID_ID, "certificate_sha256": cert,
               "apks": {abi: file_record(Path(path)) for abi, path in zip(ABIS, (arm,x64))}}
    write_json(folder/RECEIPT, receipt)
    return receipt


def matches_identity(receipt, identity):
    # Signing receipts must be from the same attempt for all product assets.
    for key, value in identity.items():
        require(receipt.get(key) == value, "signing receipt identity mismatch: " + key)


def verify_product(root, identity, public_key=None, certificate=None, minisign="minisign"):
    """Return validated signed receipts bound to manifests of exact lab-tested binaries."""
    root = Path(root)
    require({p.name for p in root.iterdir()} == set(EXPECTED) | {"windows-installer","android-signing"}, "wrong build artifact set")
    for kind in EXPECTED:
        verify(root/kind, identity["repository"], identity["commit"], identity["run_id"], identity["run_attempt"], kind)
    folder = root/"windows-installer"
    require({p.name for p in folder.iterdir()} == {SETUP,SETUP+".sig",RECEIPT}, "unexpected Windows installer file")
    windows = read_json(folder/RECEIPT)
    matches_identity(windows, identity)
    require(windows["installer"] == file_record(folder/SETUP) and windows["signature"] == file_record(folder/(SETUP+".sig")), "installer receipt mismatch")
    require(windows["client"] == file_record(root/"windows-binaries"/"pc-client.exe"), "installer and tested client receipt mismatch")
    require(hex64(windows["update_key_sha256"]), "invalid public key digest")
    android_folder = root/"android-signing"
    require({p.name for p in android_folder.iterdir()} == {RECEIPT}, "unexpected Android proof file")
    android = read_json(android_folder/RECEIPT)
    matches_identity(android, identity)
    require(android["package"] == ANDROID_ID and hex64(android["certificate_sha256"]), "invalid Android certificate")
    require(set(android["apks"]) == set(ABIS), "wrong Android ABI set")
    for abi in ABIS:
        require(android["apks"][abi] == file_record(root/f"android-apk-{abi}"/f"app-{abi}-release.apk"), "APK receipt mismatch")
    require((root/f"android-apk-{ABIS[0]}"/"pubspec.lock").read_bytes() ==
            (root/f"android-apk-{ABIS[1]}"/"pubspec.lock").read_bytes(), "locked dependencies disagree")
    if identity["signing_mode"] == "release":
        require(public_key and certificate and hex64(certificate), "protected release signing identities are required")
        actual = verify_windows_signature(folder/SETUP,(folder/(SETUP+".sig")).read_text().strip(),
                                          public_key,identity["version"],minisign)
        require(windows["update_key_sha256"] == actual, "wrong Windows update key")
        require(android["certificate_sha256"] == certificate, "wrong Android signing certificate")
    return windows, android


def release_assets(root, out, identity, public_key, certificate, minisign="minisign"):
    require(identity["signing_mode"] == "release", "test-signed builds must never be published")
    verify_product(root, identity, public_key, certificate, minisign)
    root, out = Path(root), Path(out)
    out.mkdir()
    version = identity["version"]
    base = f"https://github.com/{REPO}/releases/download/v{version}/"
    windows = root/"windows-installer"
    shutil.copyfile(windows/SETUP, out/SETUP)
    signature = (windows/(SETUP+".sig")).read_text().strip()
    write_json(out/"latest.json", {"version": version, "platforms": {"windows-x86_64": {
        "url": base+SETUP, "signature": signature}}})
    manifest = {"version":version, "version_code":identity["version_code"], "assets":{}}
    for abi in ABIS:
        name = f"p2p-doc-sync-android-{abi}.apk"
        shutil.copyfile(root/f"android-apk-{abi}"/f"app-{abi}-release.apk",out/name)
        manifest["assets"][abi] = {**file_record(out/name),"url":base+name}
    write_json(out/"android-update.json", manifest)
    with ZipFile(out/"artifact-manifests.zip","w",ZIP_DEFLATED) as z:
        for kind in EXPECTED:
            z.write(root/kind/MANIFEST,f"{kind}/{MANIFEST}")
        for kind in ("windows-installer","android-signing"):
            z.write(root/kind/RECEIPT,f"{kind}/{RECEIPT}")
    (out/"SHA256SUMS.txt").write_text("".join(f"{digest(p)}  {p.name}\n" for p in sorted(out.iterdir())),encoding="utf-8")


def main():
    import os
    p=argparse.ArgumentParser()
    p.add_argument("action",choices=("version","receipt-windows","receipt-android","assemble"))
    p.add_argument("--source",default=".")
    p.add_argument("--directory")
    p.add_argument("--client")
    p.add_argument("--arm")
    p.add_argument("--x64")
    p.add_argument("--output")
    p.add_argument("--mode",choices=("test","release"),default="test")
    args=p.parse_args()
    version,code=product_version(args.source)
    if args.action=="version":
        print(f"{version}+{code}")
        return
    identity=metadata(os.environ["GITHUB_REPOSITORY"],os.environ.get("EXPECTED_SHA",os.environ["GITHUB_SHA"]),
                      int(os.environ.get("BUILD_RUN_ID",os.environ["GITHUB_RUN_ID"])),
                      int(os.environ.get("BUILD_ATTEMPT",os.environ["GITHUB_RUN_ATTEMPT"])),version,code,args.mode)
    key=os.environ.get("DOC_SYNC_UPDATER_PUBKEY","")
    cert=os.environ.get("ANDROID_CERT_SHA256","").lower()
    if args.action=="receipt-windows":
        receipt_windows(args.directory,args.client,key,identity)
    elif args.action=="receipt-android":
        receipt_android(args.directory,args.arm,args.x64,cert,identity)
    else:
        release_assets(args.directory,args.output,identity,key,cert)


if __name__=="__main__":
    main()
