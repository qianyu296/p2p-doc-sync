"""Create/verify exact candidate artifact inventories. No signing or network I/O."""
import argparse
import hashlib
import json
import re
import stat
from pathlib import Path
from zipfile import ZipFile

EXPECTED = {
    "windows-binaries": ("pc-client.exe", "archive-server.exe"),
    "archive-server-linux": ("archive-server",),
    "android-apk-arm64-v8a": ("app-arm64-v8a-release.apk", "pubspec.lock"),
    "android-apk-x86_64": ("app-x86_64-release.apk", "pubspec.lock"),
}
MANIFEST = "artifact-manifest.json"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as inp:
        for chunk in iter(lambda: inp.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def regular(path):
    mode = path.lstat().st_mode
    require(stat.S_ISREG(mode), f"{path.name}: not a regular file")
    require(path.stat().st_size > 0, f"{path.name}: empty")


def identity(repository, sha, run_id, attempt, kind):
    require(isinstance(repository, str) and re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository), "invalid repository")
    require(isinstance(sha, str) and re.fullmatch(r"[0-9a-f]{40}", sha), "full lowercase commit SHA required")
    require(type(run_id) is int and run_id > 0, "invalid run ID")
    require(type(attempt) is int and attempt > 0, "invalid run attempt")
    require(kind in EXPECTED, "unexpected artifact kind")
    return {"schema": 1, "repository": repository, "commit": sha, "run_id": run_id, "run_attempt": attempt, "kind": kind}


def check_format(path, kind):
    if path.name == "pubspec.lock":
        require(path.stat().st_size < 2_000_000 and "packages:" in path.read_text(encoding="utf-8"), "invalid Flutter dependency lock")
        return
    if kind.startswith("android-apk-"):
        abi = kind.removeprefix("android-apk-")
        with ZipFile(path) as apk:
            names = apk.namelist()
            require(len(names) == len(set(names)), "APK duplicate ZIP members")
            require("AndroidManifest.xml" in names and "classes.dex" in names, "APK missing manifest or classes")
            native = {n for n in names if n.startswith("lib/") and n.endswith(".so")}
            require({n.split("/")[1] for n in native} == {abi}, "APK has unexpected native ABI")
            for lib in ("libflutter.so", "libapp.so", "libmobile_core.so"):
                member = f"lib/{abi}/{lib}"
                require(member in native, f"APK missing {lib}")
                with apk.open(member) as fp:
                    header = fp.read(20)
                require(len(header) == 20 and header[:6] == b"\x7fELF\x02\x01", "APK library is not little-endian ELF64")
                machine = int.from_bytes(header[18:20], "little")
                require(machine == {"arm64-v8a": 183, "x86_64": 62}[abi], "APK library machine differs from ABI")
    else:
        with path.open("rb") as fp:
            require(fp.read(4).startswith(b"MZ" if kind == "windows-binaries" else b"\x7fELF"), "unexpected binary format")


def inventory(root, kind, has_manifest):
    root = Path(root)
    require(root.is_dir() and not root.is_symlink(), "artifact root must be a real directory")
    files = set(EXPECTED[kind])
    require({p.name for p in root.iterdir()} == files | ({MANIFEST} if has_manifest else set()), "unexpected or missing artifact file")
    result = []
    for name in sorted(files):
        path = root / name
        regular(path)
        check_format(path, kind)
        result.append({"name": name, "bytes": path.stat().st_size, "sha256": digest(path)})
    return result


def create(root, repository, sha, run_id, attempt, kind):
    meta = identity(repository, sha, run_id, attempt, kind)
    meta["files"] = inventory(root, kind, False)
    path = Path(root) / MANIFEST
    with path.open("x", encoding="utf-8") as f:
        json.dump(meta, f, sort_keys=True, indent=2)
        f.write("\n")
    return meta


def verify(root, repository, sha, run_id, attempt, kind):
    path = Path(root) / MANIFEST
    regular(path)
    require(path.stat().st_size <= 64_000, "manifest too large")
    actual = json.loads(path.read_text(encoding="utf-8"))
    require(isinstance(actual, dict), "invalid manifest")
    # Successful reruns may keep successful jobs from an earlier attempt of
    # the SAME run and SHA. Reject future or different run/commit provenance.
    actual_attempt = actual.get("run_attempt")
    require(type(actual_attempt) is int and 0 < actual_attempt <= attempt, "unexpected run attempt")
    expected = identity(repository, sha, run_id, actual_attempt, kind)
    expected["files"] = inventory(root, kind, True)
    require(actual == expected, "candidate manifest, size, or SHA-256 mismatch")
    return actual


def verify_run(payload, repository, sha, run_id):
    identity(repository, sha, run_id, 1, "windows-binaries")
    require(isinstance(payload, dict) and payload.get("id") == run_id, "workflow run ID mismatch")
    require(payload.get("head_sha") == sha and payload.get("status") == "completed" and payload.get("conclusion") == "success", "wrong SHA or unsuccessful build")
    require(payload.get("path") == ".github/workflows/ci-build.yml", "not Build & Verify")
    require((payload.get("repository") or {}).get("full_name") == repository, "workflow repository mismatch")
    require((payload.get("head_repository") or {}).get("full_name") == repository, "head repository mismatch")
    attempt = payload.get("run_attempt")
    require(type(attempt) is int and attempt > 0, "missing run attempt")
    return attempt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("create", "verify", "verify-run"))
    parser.add_argument("--repository", required=True)
    parser.add_argument("--sha", required=True)
    parser.add_argument("--run-id", required=True, type=int)
    parser.add_argument("--attempt", type=int)
    parser.add_argument("--kind", choices=EXPECTED)
    parser.add_argument("--root", type=Path)
    parser.add_argument("--run-json", type=Path)
    args = parser.parse_args()
    if args.mode == "verify-run":
        require(args.run_json is not None, "workflow run JSON required")
        print(verify_run(json.loads(args.run_json.read_text(encoding="utf-8")), args.repository, args.sha, args.run_id))
        return
    require(args.root is not None and args.kind is not None and args.attempt is not None, "artifact root, kind and attempt required")
    fn = create if args.mode == "create" else verify
    result = fn(args.root, args.repository, args.sha, args.run_id, args.attempt, args.kind)
    print(f"{args.mode}: {result['kind']} {result['commit']} run {result['run_id']}")


if __name__ == "__main__":
    main()
