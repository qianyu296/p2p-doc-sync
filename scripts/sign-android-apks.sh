#!/usr/bin/env bash
# Re-sign the generated, already aligned Flutter APKs. Same cert for both ABIs.
# No production key is generated here; test credentials never leave the runner.
set -euo pipefail
fail() { printf 'Android signing: %s\n' "$*" >&2; exit 1; }
umask 077
cd "$(dirname "$0")/.."
mode="${P2P_SIGNING_MODE:?}"
[[ "$mode" = test || "$mode" = release ]] || fail "invalid signing mode"
work="$(mktemp -d "${RUNNER_TEMP:?}/p2p-signing.XXXXXX")"
trap 'rm -rf -- "$work"' EXIT
keystore="$work/signing.p12"
if [[ "$mode" = release ]]; then
    [[ "${GITHUB_REF:?}" = refs/heads/main && "${GITHUB_EVENT_NAME:?}" = workflow_dispatch ]]
    : "${P2P_ANDROID_KEYSTORE_BASE64:?missing protected keystore}" "${P2P_ANDROID_KEYSTORE_PASSWORD:?missing protected store password}" "${P2P_ANDROID_KEY_ALIAS:?missing protected key alias}" "${P2P_ANDROID_KEY_PASSWORD:?missing protected key password}" "${P2P_ANDROID_CERT_SHA256:?missing pinned certificate SHA-256}"
    printf '%s' "$P2P_ANDROID_KEYSTORE_BASE64" | base64 -d > "$keystore"
else
    export P2P_ANDROID_KEYSTORE_PASSWORD="$(openssl rand -hex 24)"
    export P2P_ANDROID_KEY_PASSWORD="$P2P_ANDROID_KEYSTORE_PASSWORD"
    export P2P_ANDROID_KEY_ALIAS=ci-test-only
    echo "::add-mask::$P2P_ANDROID_KEYSTORE_PASSWORD"
    keytool -genkeypair -storetype PKCS12 -keystore "$keystore" -alias "$P2P_ANDROID_KEY_ALIAS" \
        -storepass:env P2P_ANDROID_KEYSTORE_PASSWORD -keypass:env P2P_ANDROID_KEY_PASSWORD \
        -dname 'CN=P2P CI TEST ONLY' -keyalg RSA -keysize 3072 -validity 30 >/dev/null || fail "test key generation failed"
fi
sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:?}}"
# Use the SDK toolchain, not an arbitrary downloaded signer.
mapfile -t tools < <(find -L "$sdk/build-tools" -mindepth 1 -maxdepth 1 -type d | sort -Vr)
bt=""
for candidate in "${tools[@]}"; do
    if [[ -x "$candidate/apksigner" && -x "$candidate/aapt" ]]; then
        bt="$candidate"
        break
    fi
done
[[ -n "$bt" ]] || fail "no complete Android SDK build-tools installation"
printf 'Android signing: using build-tools %s\n' "${bt##*/}"
version="$(python3 product_release.py version)"
code="${version#*+}"; version="${version%+*}"
apks="mobile-app/build/app/outputs/flutter-apk"
certificate=""
for abi in arm64-v8a x86_64; do
    src="$apks/app-$abi-release.apk"
    dst="$work/$abi.apk"
    [[ -s "$src" ]] || fail "$abi APK missing"
    printf 'Android signing: validating %s version %s (%s)\n' "$abi" "$version" "$code"
    check_package() {
        local badging package_line
        badging="$("$bt/aapt" dump badging "$1")" || fail "$abi APK badging unavailable"
        package_line="$(sed -n '/^package: /p' <<< "$badging")"
        printf 'Android signing: %s %s\n' "$abi" "$package_line"
        [[ "$package_line" == *"name='com.local.p2p_doc_sync_mobile'"* &&
           "$package_line" == *"versionCode='$code'"* &&
           "$package_line" == *"versionName='$version'"* ]] ||
            fail "$abi APK package/version does not match product metadata"
    }
    check_package "$src"
    "$bt/apksigner" sign --ks "$keystore" --ks-key-alias "$P2P_ANDROID_KEY_ALIAS" \
        --ks-pass env:P2P_ANDROID_KEYSTORE_PASSWORD --key-pass env:P2P_ANDROID_KEY_PASSWORD \
        --out "$dst" "$src" || fail "$abi APK signing failed"
    details="$("$bt/apksigner" verify --verbose --print-certs "$dst")" || fail "$abi APK signature verification failed"
    cert="$(printf '%s\n' "$details" | sed -n 's/^Signer #1 certificate SHA-256 digest: //p' | tr '[:upper:]' '[:lower:]')"
    [[ "$cert" =~ ^[a-f0-9]{64}$ ]] || fail "$abi APK certificate digest unavailable or ambiguous"
    [[ "$(printf '%s\n' "$details" | grep -cE '^Signer #[0-9]+ certificate SHA-256 digest:')" = 1 ]] || fail "$abi APK must have exactly one signing certificate"
    if [[ "$mode" = release ]]; then [[ "$cert" = "${P2P_ANDROID_CERT_SHA256,,}" ]] || fail "$abi APK certificate pin mismatch"; fi
    if [[ -n "$certificate" ]]; then [[ "$cert" = "$certificate" ]] || fail "ABI signing certificates disagree"; fi
    certificate="$cert"
    check_package "$dst"
    mv -- "$dst" "$src"
done
export ANDROID_CERT_SHA256="$certificate"
mkdir -p dist/android-signing
python3 product_release.py receipt-android --directory dist/android-signing --mode "$mode" \
    --arm "$apks/app-arm64-v8a-release.apk" --x64 "$apks/app-x86_64-release.apk"
