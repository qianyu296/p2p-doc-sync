"""Parse successful apksigner --verbose --print-certs output, old and SDK 37+.

Callers MUST separately require apksigner verification to exit successfully.
Accept only a single signer and a single unambiguous certificate, not rotation
or multiple signers. Do not match public key fingerprints or SourceStamp.
"""
import re
import sys


def certificate_digest(details: str) -> str:
    signers = re.findall(r"(?m)^Number of signers: ([0-9]+)\s*$", details)
    if signers != ["1"]:
        raise ValueError("expected exactly one verified APK signer")
    all_certificate_lines = [
        line for line in details.splitlines() if "certificate SHA-256 digest:" in line
    ]
    if len(all_certificate_lines) != 1:
        raise ValueError("expected one APK signing certificate digest")
    match = re.fullmatch(
        r"(?:Signer #1|V[1-4](?:\.[0-9]+)? Signer:) certificate SHA-256 digest: ([a-fA-F0-9]{64})",
        all_certificate_lines[0],
    )
    if not match:
        raise ValueError("unknown apksigner certificate digest format")
    return match[1].lower()


if __name__ == "__main__":
    try:
        print(certificate_digest(sys.stdin.read()))
    except ValueError as exc:
        print(f"Android certificate check: {exc}", file=sys.stderr)
        sys.exit(1)
