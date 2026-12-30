#!/usr/bin/env python3
"""Fail closed before starting an internet-facing v1.7 private relay.

This is project policy validation, not a replacement for iroh-relay's
configuration parser. Python 3.11+; no network or host changes.
"""
import argparse
import ipaddress
import pathlib
import re
import sys
import tomllib
import urllib.parse


def validate(config: dict) -> list[str]:
    errors = []
    access = config.get("access")
    if not isinstance(access, dict) or set(access) != {"allowlist"}:
        errors.append("Only explicit access.allowlist is permitted.")
    else:
        ids = access["allowlist"]
        if (not isinstance(ids, list) or not (2 <= len(ids) <= 128)
                or any(not isinstance(x, str) or not re.fullmatch("[0-9a-f]{64}", x)
                       or x == "0" * 64 for x in ids)
                or len(set(ids)) != len(ids)):
            errors.append("Provide 2–128 unique real lowercase public Endpoint IDs (PC and phone).")
    if config.get("enable_relay") is not True:
        errors.append("enable_relay must be true.")
    if config.get("enable_metrics") is not False:
        errors.append("Metrics must not be exposed by the default private service.")
    if config.get("min_protocol_version") != "iroh-relay-v3":
        errors.append("Require relay protocol v3 for URL-bound handshakes.")
    urls = config.get("relay_urls", [])
    domain = None
    if isinstance(urls, list) and len(urls) == 1 and isinstance(urls[0], str):
        try:
            url = urllib.parse.urlsplit(urls[0])
            domain = url.hostname
            if (url.scheme != "https" or not domain or url.username or url.password
                    or url.query or url.fragment or url.path != "/" or url.port not in (None, 443)):
                domain = None
            if domain:
                try:
                    ipaddress.ip_address(domain)
                    domain = None
                except ValueError:
                    pass
                if domain and (domain.endswith((".example", ".test", ".invalid", ".localhost",
                                                 ".iroh.link", ".n0.computer"))
                               or domain in ("example.com", "relay.example.com", "localhost")
                               or "." not in domain):
                    domain = None
        except ValueError:
            domain = None
    if not domain:
        errors.append("Set one real owned HTTPS relay DNS root URL on TCP 443.")
    tls = config.get("tls")
    if not isinstance(tls, dict):
        errors.append("TLS certificate configuration is required.")
    else:
        hostname = tls.get("hostname")
        if not domain or hostname not in ([domain], domain):
            errors.append("TLS hostname must match relay_urls.")
        if tls.get("cert_mode") not in ("LetsEncrypt", "Manual", "Reloading"):
            errors.append("Use a trusted TLS certificate.")
        if tls.get("dangerous_http_only", False):
            errors.append("HTTP-only mode is forbidden.")
        if tls.get("cert_mode") == "LetsEncrypt":
            contact = tls.get("contact", "")
            if (not isinstance(contact, str) or "@" not in contact
                    or "example.com" in contact or tls.get("prod_tls") is not True):
                errors.append("Configure a real ACME contact and production certificate.")
    limits = config.get("limits", {})
    rx = limits.get("client", {}).get("rx", {}) if isinstance(limits, dict) else {}
    if not isinstance(rx, dict) or not (isinstance(rx.get("bytes_per_second"), int)
                                      and 1 <= rx["bytes_per_second"] <= 1024**3):
        errors.append("Set an explicit per-client ingress rate limit.")
    if not isinstance(limits, dict) or not isinstance(limits.get("accept_conn_limit"), (int, float)) or limits["accept_conn_limit"] <= 0:
        errors.append("Set a positive connection admission rate limit.")
    return errors


def self_test() -> None:
    from copy import deepcopy
    # These are fixed fixture public keys; no network calls occur.
    ids = ["d54207da194977dcf46adbfec2bc2e75b52d5a8a42184fedfdc00024f0e3e8da",
           "0b513ad9b4924015ca0902ed079044d3ac5dbec2306f06948c10da8eb6e39f2d"]
    example = tomllib.loads(pathlib.Path(__file__).with_name("relay.example.toml").read_text())
    assert validate(example), "unconfigured template must not start"
    config = deepcopy(example)
    config["relay_urls"] = ["https://relay.test-owner.net/"]
    config["tls"]["hostname"] = ["relay.test-owner.net"]
    config["tls"]["contact"] = "admin@test-owner.net"
    config["access"]["allowlist"] = ids
    assert not validate(config), validate(config)
    for changes in (
        {"access": "everyone"}, {"access": {"allowlist": []}},
        {"relay_urls": ["http://relay.test-owner.net/"]}, {"tls": None},
        {"min_protocol_version": "iroh-relay-v2"}, {"enable_metrics": True},
        {"limits": {}},
    ):
        denied = deepcopy(config)
        denied.update(changes)
        assert validate(denied), changes
    print("PASS: unconfigured/open/insecure relay configurations are rejected")

def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("config", type=pathlib.Path, nargs="?")
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return 0
    if args.config is None:
        parser.error("config path is required")
    try:
        with args.config.open("rb") as file:
            configuration = tomllib.load(file)
        problems = validate(configuration)
    except (OSError, ValueError, TypeError, AttributeError):
        problems = ["Cannot read or parse relay configuration."]
    if problems:
        for problem in problems:
            print(f"DENIED: {problem}", file=sys.stderr)
        return 1
    print("PASS: private relay policy checks (no network changes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
