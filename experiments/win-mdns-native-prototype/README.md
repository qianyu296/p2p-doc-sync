# Win32 DNS-SD isolated adapter proof (#34-D)

**Deliberately dormant.** This standalone library has no executable, no production
entry, no UI/IPC registration, no real device activation, no new product package
or product Cargo.lock. Linux tests exercise the pure advertisement policy and
lifecycle. Windows cross-target `cargo check --tests` type-checks the real FFI and
an allocation-only test; it does not run Windows or send any network traffic.

## Evidence

* `cargo test --locked --offline`: 10/10 passed (5 existing policy and 5 lifecycle).
* `cargo check --locked --offline --target x86_64-pc-windows-msvc --tests`: passed.
  Exact SDK Rust 1.101.0 with real MSVC target std; cross-check, not link/run or
  captures. Windows-only test constructs and verifies an OS DNS instance without
  calling DnsServiceRegister; that test has not run on a Windows machine.
* Exact existing project crate `windows-sys 0.59.0`, Foundation and
  NetworkManagement_Dns features. Existing Iroh 1.7.0 identity and sha2 0.10.9
  reused in standalone harness. No mdns-sd dependency.

## Safety contract, not production activation

The policy takes only actual bound socket and current private physical interface
snapshots; the isolated FFI adapter validates nonzero interface, private unicast,
actual nonzero port from planner, exact canonical lowercase NodeId and synthetic
names again. It passes one address family explicitly and only `id` TXT,
`unicastEnabled=false` and nonzero InterfaceIndex, with no credentials.
DnsServiceConstructInstance receives NUL-terminated stable UTF-16 input; callback
readback checks synthetic names, port, explicit A/AAAA, singleton exact key/value
and any nonzero interface index. Windows documents callback interface index as
discovery metadata, so zero on a returned instance is not proof of actual
interface routing. DNS names may have a sole final root dot/case normalization;
TXT remains exact. Native sender has no control over RR TTL; receiver must use
local <=10s memory candidate window, network generation and selected network.
Traffic and any metadata injected by the OS are **not yet packet verified**.
IPv4 uses Microsoft's DNS-specific IP4_ADDRESS host-order numeric description
(0x7F000001 for 127.0.0.1), distinct from WinSock sockaddr encoding; IPv6 uses
16 octets. Construction/read-back type-check is not proof of on-wire bytes.

The integration must supply a real, current NLM/physical interface proof
(Private, up, multicast, real Wi-Fi/Ethernet, family-specific actual index,
assigned unicast, no VPN/public/unknown/domain; no stale snapshot), the actual
Iroh bound socket list, and explicit opt-in. There is deliberately no Windows
network-provider or live registration test in this harness. The prototype
`unsafe Session::begin` has no callers and must not be exposed through a UI or
accepted with untrusted snapshots. It is not safe to invoke until controlled
Windows packet capture confirms exact interface, no off-link/public DNS/extra
real metadata, proper A/AAAA byte order, and withdrawal behavior. Receiver
discovery never authenticates/auto-pairs; fixed QUIC NodeId and existing device
Token authorization remain mandatory.

## Lifetime handling

Microsoft [register](https://learn.microsoft.com/en-us/windows/win32/api/windns/nf-windns-dnsserviceregister)
documents async PENDING and registration bound to process lifetime,
[cancel](https://learn.microsoft.com/en-us/windows/win32/api/windns/nf-windns-dnsserviceregistercancel)
does not promise a terminal callback on cancellation,
[deregister](https://learn.microsoft.com/en-us/windows/win32/api/windns/nf-windns-dnsservicederegister)
requires the original request and null cancel parameter. A nonnull
[completion instance](https://learn.microsoft.com/en-us/windows/win32/api/windns/nc-windns-dns_service_register_complete)
must be freed with DnsServiceFreeInstance. Keep the original constructed instance
distinct and alive after registration: Mumble's actual Windows regression
[#7071](https://github.com/mumble-voip/mumble/issues/7071) and merged
[#7133](https://github.com/mumble-voip/mumble/pull/7133) identify dereferencing
an early-freed DNS_SERVICE_INSTANCE during deregister. We independently use a
conservative bounded process-lifetime arena; no copying from that project.

* Frame holds DnsServiceConstructInstance allocation, exact original request,
  cancel storage in UnsafeCell, immutable stable callback Context, UTF-16 and
  address backing. Callback uses atomics + bounded non-blocking event channel;
  no lock-dependent I/O, no raw logging, no panic across FFI. Callback copy
  gets freed once, excluding an alias of the original allocation.
* Only a single thread owns native request calls; no unsafe Send/Sync impl.
  Retain the entire frame to helper process exit, even on timeout/error/cancel.
  At most **one** slot per prototype process. Never reuse a stale context or
  free request on cancellation success. This is intentional bounded memory
  retention, not a general long-lived in-process API.
* Lifecycle: PENDING is not success. Exact successful callback and current
  epoch/consent returns RegistrationConfirmed (not wire delivery). Disable/
  generation change while pending issues Cancel; late success deregisters using
  the same original request. Invalid/timeout/error/mismatched/duplicate event
  blocks new registrations; successful removal, cancellation timeout or
  uncertain error returns MustExit. A future dedicated helper **must exit** on
  MustExit or supervisor loss (Windows unregisters at process exit); cannot
  leave a dormant helper advertising. Caller must keep polling a fresh OS
  snapshot; no activation in the main desktop process. For multiple records a
  bounded dedicated helper process per epoch with explicitly retained slots
  may replace this one-record proof only after real callback/exit tests.

## Next proof

Before exposing opt-in runtime functionality, implement reviewed private
interface + epoch provider (NLM and IP Helper; overlapping/ambiguous rejected),
read-only `TrustedP2pNode::bound_udp_sockets()` accessor over
`self.endpoint.bound_sockets()` (not NAT-mixed reachability), and supervised
bounded helper. On an isolated actual Windows private Wi-Fi/Ethernet, use
synthetic fixture opt-in and capture 5353 + sender/receiver addresses:
verify service exact, only ID, target host synthetic, A/AAAA and actual bound
port, no public network DNS or extraneous metadata, scope isolation, callback
life, cancellation/reregister, network profile change, disconnect/exit
withdrawal, TTL behavior. Android NSD selected network must accept matching
trusted NodeId hints only and pinned QUIC + existing device Token. Real Windows
capture is still a blocker; report as incomplete, never substitute status for
observed packets.
