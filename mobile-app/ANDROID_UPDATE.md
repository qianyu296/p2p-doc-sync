# Android in-app update channel

The My tab checks the project's latest **stable** GitHub Release on startup and
foreground resume (automatic checks are throttled to 15 minutes). Manual
checking is always possible. A new version shows a red dot on My and the
application update card; tapping Download and install is the only action that
downloads an APK. Checking never starts an installation or sends device
credentials or documents.

Official manifest: `https://github.com/qianyu296/p2p-doc-sync/releases/latest/download/android-update.json`.

Example (replace illustrative size and hash with measured values from the
**actual signed release outputs**; the same code applies to both splits):

```json
{
  "version": "0.1.1",
  "version_code": 10002,
  "assets": {
    "arm64-v8a": {
      "name": "p2p-doc-sync-android-arm64-v8a.apk",
      "url": "https://github.com/qianyu296/p2p-doc-sync/releases/download/v0.1.1/p2p-doc-sync-android-arm64-v8a.apk",
      "sha256": "<64 lowercase SHA-256 hex digits>",
      "size": 41174624
    },
    "x86_64": {
      "name": "p2p-doc-sync-android-x86_64.apk",
      "url": "https://github.com/qianyu296/p2p-doc-sync/releases/download/v0.1.1/p2p-doc-sync-android-x86_64.apk",
      "sha256": "<64 lowercase SHA-256 hex digits>",
      "size": 44811858
    }
  }
}
```

Manifest names, URLs, sizes, digests and version comparisons are strict.
Redirects are limited to the same official repository and GitHub's official
release-asset CDN, over HTTPS only. The app chooses the first supported ABI
from Android's native list, streams into its private cache, verifies exact size
and SHA-256, and checks again before using a cached APK. No arbitrary URL or
automatic background install is accepted.

The native Android updater separately validates the APK cache path, size,
SHA-256, package name, version name, **strictly increasing** version code and
exact installed signing certificate(s) before granting a narrowly scoped,
temporary URI to the system installer. Android itself still performs a normal
signature and compatibility check and shows its own confirmation UI. If Android
requires permission to install unknown applications, it opens the relevant
system setting; after enabling permission the user returns and taps Download
and install again (the exact verified cached APK is reused). The updater does
not uninstall the old application or erase data. After a successful system
installation, the OS can offer to open the new version.

## Build / release prerequisites

- Use Flutter 3.50.4 and run `python3 mobile-app/install_android_update_overlay.py`
  after the existing generated Android scaffold / permissions setup. The
  script keeps the existing package ID `com.local.p2p_doc_sync_mobile`, copies
  the native channel / private provider, and grants only the normal Android
  REQUEST_INSTALL_PACKAGES permission.
- `flutter build apk --release --split-per-abi` must produce the same actual
  version code for both splits. The overlay writes
  `force-version-code-ignoring-abi=true` and takes the version code from
  pubspec.yaml (initial 10002, deliberately higher than prior Flutter ABI
  codes 2001/4001). Future pubspec versions must rise monotonically.
- The official production APKs need a single persistent **private Android
  release signing key** across both ABIs and all future versions. Never
  commit the key or its passwords; use protected release CI credentials.
  Verify the APK's actual package ID, version name/code, ABI and signer
  fingerprints before publishing, and derive the manifest sizes/hashes from
  the exact verified signed files. Do not publish a prerelease to the stable
  update channel; release asset URL tags must be stable versions.
- The earlier v0.1.0-rc.1 was a debug-signed test package. If its installed
  signer differs from the production key, Android cannot upgrade that existing
  installation in place. No app logic can legitimately bypass this restriction.
  The update channel must never recommend uninstalling an app containing private
  credentials/data. Treat that first transition separately, after the user
  explicitly chooses an appropriate migration and backup plan. Once a
  production-signed installation is in place, ordinary same-cert upgrades
  preserve application data and credentials.

## Verification

`flutter test --no-pub test/app_update_test.dart` covers strict manifest/version
and ABI selection, redirect trust, invalid hash rejection, retest of cached
files, native bridge method/arguments, and the actual HomePage red dot,
manual download, system permission feedback and signature failure behavior.
`python3 mobile-app/test_android_update_overlay.py` tests generated manifest
preservation, scoped provider, ABI code configuration and idempotence. A real
Android CI/device test should install a fixture-signed first version, store
device settings, then use a second version signed with the **same fixture
key** to prove a normal system confirmation succeeds and the stored settings
remain. An APK signed with a different fixture key must be rejected. Actual
physical device and protected production signer verification remain separate
release gates, not implied by unit tests.
