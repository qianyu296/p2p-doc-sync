# Product installer + update release gate

This is the new distribution path requested in #29. The old 0.1.0 prerelease
remains as historical test evidence and does not become the update channel.

## Public download layout

- Windows x64: **one** `p2p-doc-sync-windows-x64-setup.exe` NSIS per-user
  installer (WebView2). No standalone desktop or server executable to select.
- Android: `p2p-doc-sync-android-arm64-v8a.apk` (most phones) or the x86_64
  simulator variant. Both use the same package ID, stable certificate and
  monotonically increasing versionCode. See [Android update](mobile-app/ANDROID_UPDATE.md).
- Server: clone/check out this release tag and follow
  [SERVER_SOURCE_DEPLOYMENT.md](SERVER_SOURCE_DEPLOYMENT.md). The local
  Windows/Linux server binaries remain internal CI artifacts only.
- `latest.json`, `android-update.json`, `SHA256SUMS.txt` and
  `artifact-manifests.zip` are metadata, not programs users must install.

Both applications check the official GitHub stable release, show a red dot for
an available update, and download only on deliberate user interaction. The
Windows installer is authenticated using Tauri's embedded public key and
version-bound signature. It is distinct from Windows Authenticode (SmartScreen
may still warn until a code-signing certificate is provisioned). Android's
system package installer requires user confirmation. A same-certificate
installation with greater versionCode preserves application data; it will not
automatically uninstall an old package.

## Version and signing setup (repository owner)

Set a protected GitHub Actions environment named `release-signing` restricted to
`main` and with a required reviewer. Do not expose its signing secrets to pull
requests or fork workflows. Do not commit, paste into issues, or log any private
key. Keep offline encrypted backups of the original keys: replacing them breaks
in-place updates. Configure:

| Scope | Name | Value |
|---|---|---|
| Environment secret | TAURI_SIGNING_PRIVATE_KEY | Tauri private key content |
| Environment secret | TAURI_SIGNING_PRIVATE_KEY_PASSWORD | key password |
| Environment variable | P2P_TAURI_UPDATER_PUBKEY | Tauri public key content |
| Environment secret | P2P_ANDROID_KEYSTORE_BASE64 | base64 of persistent signing keystore |
| Environment secret | P2P_ANDROID_KEYSTORE_PASSWORD | store password |
| Environment secret | P2P_ANDROID_KEY_ALIAS | signing alias |
| Environment secret | P2P_ANDROID_KEY_PASSWORD | key password |
| Environment variable | P2P_ANDROID_CERT_SHA256 | lowercase stable certificate fingerprint |

Generating and provisioning the actual signing keys is an owner-controlled
step, never part of a pull request. The public key may be public; its pinned
value must match both installer and updater signatures. CI test mode uses
ephemeral keys (not eligible for the stable channel). Use a distinct stable
Android signing certificate from a test debug keystore. Version 0.1.1 uses
Android code 10002, above prior split-ABI test codes 2001/4001. Going forward
increase both semantic version and version code across platforms. The
`0.1.0-rc.1` APK was not built with a persistent production certificate, so
its first transition cannot be promised to preserve data by in-place upgrade.
If the system reports a signature mismatch, keep the old app and back up
necessary records; decide on migration deliberately. Never ask the user to
uninstall automatically.

## Build and gate

1. Review the branch. Run targeted platform, protocol and preflight tests.
2. After approval, run `Build & Verify` on the exact candidate; the default
   test mode produces a CI-only signed NSIS setup and both APKs. Never publish
   these using the stable publisher. To produce stable assets, manually
   dispatch on main with `sign_for_release=true` after the owner-protected
   environment and identities are ready.
3. Run Artifact Integration Lab on the exact successful build ID and candidate
   SHA. It installs the actual NSIS setup, verifies installed executable hash
   against the tested binary, runs the existing Windows/Linux functional
   tests, and performs the Android real APK UI tests including a same-signed
   reinstall with retained authorization.
4. Complete two-version signed upgrade and restart testing on Windows and
   Android, actual camera and WAN verification, and obtain explicit publication
   approval. A same-version reinstall alone is not proof of a two-version
   upgrade. **First stable release should not claim physical camera validation
   or real network/production deployment if not performed.**
5. Run the manual Publish verified client installers workflow on main with
   matching build ID, lab ID, exact SHA and unique tag (e.g. `v0.1.1`).
   The workflow checks source, reports, signatures, certificate pin and all
   artifact hashes before drafting and verifying assets. It will not publish
   test-signed files, overwrite a tag or roll the channel backwards. Existing
   installations use GitHub's latest stable release, not arbitrary releases
   or mutable development binaries.
