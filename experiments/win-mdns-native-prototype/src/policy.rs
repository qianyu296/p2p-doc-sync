//! #34-D isolated policy proof. Test-only: NO Windows advertising, network IO,
//! packet generation, resolver, dependency additions or runtime registration.
//! A future Windows adapter must supply validated local interface snapshots and
//! actual Iroh bound sockets, validate the network epoch, and implement the
//! reviewed DNS-SD lifecycle before this policy can be enabled.
use sha2::{Digest, Sha256};
use shared_core::NodeId;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, SocketAddr},
    time::Duration,
};

const SERVICE: &str = "_p2p-doc-sync._udp.local.";
const TTL_SECONDS: u32 = 60;
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const SNAPSHOT_MAX_AGE: Duration = Duration::from_secs(5);
const MAX_RECORDS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NetworkCategory {
    Private,
    Public,
    Domain,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Link {
    Ethernet,
    Wifi,
    Other,
}

/// Obtained only from an OS adapter-local unicast address, never from a peer,
/// WebView, heartbeat or a DNS lookup. The non-zero index is family-specific.
#[derive(Clone, Copy, Debug)]
struct LocalAddress {
    index: u32,
    ip: IpAddr,
    category: NetworkCategory,
    link: Link,
    up: bool,
    multicast: bool,
    physically_connected: bool,
}

#[derive(Clone, Debug)]
struct Snapshot {
    // Must be the current process-local network epoch, advanced by network
    // profile/link/IP changes and endpoint rebinds. Not a persistent adapter ID.
    epoch: u64,
    observed_at: Duration,
    local: Vec<LocalAddress>,
    // Exact Iroh Endpoint::bound_sockets() output, NOT reachability/NAT hints.
    bound: Vec<SocketAddr>,
}

/// Outgoing DNS-SD description. There are no unrestricted string input fields
/// from a user or server. Interface index is a local registration selector only.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Record {
    interface_index: u32,
    // Service owner (PTR), service instance (PTR destination / SRV/TXT owner),
    // and synthetic target host (SRV target / A or AAAA owner).
    service: &'static str,
    instance: String,
    host: String,
    txt: String,
    port: u16,
    address: IpAddr,
    ttl_seconds: u32,
}

fn private_unicast(ip: IpAddr) -> bool {
    match ip {
        // RFC1918 only. Exclude unspecified, APIPA, multicast, public and
        // CGNAT/overlay space. The provider additionally verifies the actual
        // assigned address is preferred unicast, not a subnet broadcast.
        IpAddr::V4(v4) => v4.is_private(),
        // ULA only. Link-local needs a receiving-interface zone ID, not a
        // remotely advertised scope; defer it until handset support is proven.
        IpAddr::V6(v6) => v6.octets()[0] & 0xfe == 0xfc,
    }
}

fn matches_bound(ip: IpAddr, bound: SocketAddr) -> bool {
    bound.port() != 0
        && !matches!(bound, SocketAddr::V6(v6) if v6.scope_id() != 0)
        && ip.is_ipv4() == bound.is_ipv4()
        && (bound.ip().is_unspecified() || bound.ip() == ip)
}

fn record(node: NodeId, local: LocalAddress, port: u16) -> Record {
    // The exact NodeId is 64 lower-hex characters (not a legal one-label DNS
    // name); it belongs in TXT. Derive short synthetic labels from public
    // identity/address/port and local index, never OS hostname/device label.
    let id = node.to_string();
    let mut hash = Sha256::new();
    hash.update(b"docsync-mdns-label-v1");
    hash.update(node.as_bytes());
    hash.update(local.index.to_be_bytes());
    hash.update(port.to_be_bytes());
    match local.ip {
        IpAddr::V4(ip) => hash.update(ip.octets()),
        IpAddr::V6(ip) => hash.update(ip.octets()),
    }
    let digest = hash.finalize();
    let tag = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Record {
        interface_index: local.index,
        service: SERVICE,
        instance: format!("ds-{tag}.{SERVICE}"),
        host: format!("ds-host-{tag}.local."),
        txt: format!("id={id}"),
        port,
        address: local.ip,
        ttl_seconds: TTL_SECONDS,
    }
}

/// No records when disabled, stale, unknown, not bound, unsafe or ambiguous.
/// The interface provider must establish the real category and physical link
/// identity; seeing a RFC1918 address alone never establishes permission.
fn plan(
    enabled: bool,
    node: NodeId,
    current_epoch: u64,
    now: Duration,
    snapshot: Option<&Snapshot>,
) -> Vec<Record> {
    let Some(snapshot) = snapshot.filter(|s| {
        enabled
            && current_epoch != 0
            && s.epoch == current_epoch
            && now
                .checked_sub(s.observed_at)
                .is_some_and(|age| age <= SNAPSHOT_MAX_AGE)
            && s.local.len() <= 64
            && s.bound.len() <= MAX_RECORDS
    }) else {
        return Vec::new();
    };

    // Conflicting snapshots about the same interface/address or duplicate
    // addresses mapped to separate interfaces are unsafe to advertise.
    let mut address_indices = BTreeMap::<IpAddr, BTreeSet<u32>>::new();
    let mut eligibility = BTreeMap::<(u32, IpAddr), bool>::new();
    for local in &snapshot.local {
        address_indices
            .entry(local.ip)
            .or_default()
            .insert(local.index);
        let eligible = local.index != 0
            && local.category == NetworkCategory::Private
            && matches!(local.link, Link::Wifi | Link::Ethernet)
            && local.up
            && local.multicast
            && local.physically_connected
            && private_unicast(local.ip);
        eligibility
            .entry((local.index, local.ip))
            .and_modify(|previous| *previous &= eligible)
            .or_insert(eligible);
    }

    let mut records = BTreeSet::new();
    for &local in &snapshot.local {
        if eligibility.get(&(local.index, local.ip)) != Some(&true)
            || address_indices
                .get(&local.ip)
                .is_none_or(|indices| indices.len() != 1)
        {
            continue;
        }
        for &bound in &snapshot.bound {
            if matches_bound(local.ip, bound) {
                records.insert(record(node, local, bound.port()));
                if records.len() > MAX_RECORDS {
                    return Vec::new();
                }
            }
        }
    }
    records.into_iter().collect()
}

/// Acknowledged registered records of a hypothetical native adapter. The
/// adapter must update this only after successful callbacks, not optimistically.
#[derive(Debug)]
struct Registered {
    epoch: u64,
    records: Vec<Record>,
    refreshed_at: Duration,
}

#[derive(Debug, PartialEq, Eq)]
struct Transition {
    // Withdraw/goodbye must use TTL zero. Completion or timeout of deregister
    // must precede new registrations on that interface, fail closed otherwise.
    goodbye: Vec<Record>,
    register: Vec<Record>,
    refresh: Vec<Record>,
}

fn transition(previous: &Registered, epoch: u64, now: Duration, wanted: &[Record]) -> Transition {
    if epoch == 0 || epoch < previous.epoch || now < previous.refreshed_at {
        // A stale callback/clock discontinuity must never resurrect an
        // earlier network snapshot. Withdraw instead of publishing guesses.
        return Transition {
            goodbye: previous
                .records
                .iter()
                .cloned()
                .map(|mut old| {
                    old.ttl_seconds = 0;
                    old
                })
                .collect(),
            register: Vec::new(),
            refresh: Vec::new(),
        };
    }
    let same_epoch = previous.epoch == epoch;
    let refresh_due = now
        .checked_sub(previous.refreshed_at)
        .is_none_or(|age| age >= REFRESH_INTERVAL);
    let goodbye = previous
        .records
        .iter()
        .filter(|old| !same_epoch || !wanted.contains(old))
        .cloned()
        .map(|mut old| {
            old.ttl_seconds = 0;
            old
        })
        .collect();
    let register = wanted
        .iter()
        .filter(|new| !same_epoch || !previous.records.contains(new))
        .cloned()
        .collect();
    let refresh = wanted
        .iter()
        .filter(|new| same_epoch && refresh_due && previous.records.contains(new))
        .cloned()
        .collect();
    Transition {
        goodbye,
        register,
        refresh,
    }
}

fn node() -> NodeId {
    // RFC8032 Ed25519 public test vector, no private fixture data.
    "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        .parse()
        .unwrap()
}
fn addr(index: u32, ip: &str) -> LocalAddress {
    LocalAddress {
        index,
        ip: ip.parse().unwrap(),
        category: NetworkCategory::Private,
        link: Link::Wifi,
        up: true,
        multicast: true,
        physically_connected: true,
    }
}
fn snap(epoch: u64, at: u64, local: Vec<LocalAddress>, bound: &[&str]) -> Snapshot {
    Snapshot {
        epoch,
        observed_at: Duration::from_secs(at),
        local,
        bound: bound.iter().map(|a| a.parse().unwrap()).collect(),
    }
}
fn plan_at(enabled: bool, epoch: u64, now: u64, snapshot: Option<&Snapshot>) -> Vec<Record> {
    plan(enabled, node(), epoch, Duration::from_secs(now), snapshot)
}

#[test]
fn default_off_and_fail_closed_on_unknown_stale_network_snapshots() {
    let s = snap(2, 10, vec![addr(4, "192.168.20.15")], &["0.0.0.0:44000"]);
    assert!(plan_at(false, 2, 10, Some(&s)).is_empty());
    assert!(plan_at(true, 0, 10, Some(&s)).is_empty());
    assert!(plan_at(true, 1, 10, Some(&s)).is_empty());
    assert!(plan_at(true, 3, 10, Some(&s)).is_empty());
    assert!(plan_at(true, 2, 16, Some(&s)).is_empty());
    assert!(plan_at(true, 2, 9, Some(&s)).is_empty());
    assert!(plan_at(true, 2, 10, None).is_empty());
    assert_eq!(plan_at(true, 2, 15, Some(&s)).len(), 1);
}

#[test]
fn only_private_physical_multicast_up_interfaces_and_assigned_unicast() {
    let good = addr(3, "10.10.2.4");
    let good6 = addr(8, "fd01::25");
    let s = snap(
        3,
        12,
        vec![
            good,
            good6,
            LocalAddress {
                category: NetworkCategory::Public,
                ..addr(4, "192.168.1.2")
            },
            LocalAddress {
                category: NetworkCategory::Domain,
                ..addr(5, "172.16.2.3")
            },
            LocalAddress {
                category: NetworkCategory::Unknown,
                ..addr(6, "10.0.0.1")
            },
            LocalAddress {
                link: Link::Other,
                ..addr(7, "192.168.4.7")
            },
            LocalAddress {
                physically_connected: false,
                ..addr(9, "192.168.4.9")
            },
            LocalAddress {
                up: false,
                ..addr(11, "192.168.4.11")
            },
            LocalAddress {
                multicast: false,
                ..addr(12, "192.168.4.12")
            },
            LocalAddress {
                link: Link::Ethernet,
                ..addr(0, "192.168.4.13")
            },
            addr(14, "8.8.8.8"),
            addr(15, "100.64.1.2"),
            addr(16, "169.254.2.1"),
            addr(17, "127.0.0.1"),
            addr(18, "224.0.0.251"),
            addr(19, "0.0.0.0"),
            addr(20, "fe80::25"),
            addr(21, "2001:db8::25"),
            addr(22, "::"),
            addr(23, "::1"),
            addr(24, "::ffff:192.168.1.2"),
        ],
        &["0.0.0.0:43001", "[::]:43002"],
    );
    let out = plan_at(true, 3, 12, Some(&s));
    assert_eq!(
        out.iter()
            .map(|r| (r.interface_index, r.address, r.port))
            .collect::<Vec<_>>(),
        vec![(3, good.ip, 43001), (8, good6.ip, 43002)]
    );
    for r in out {
        assert_eq!(r.service, SERVICE);
        assert_eq!(r.txt, format!("id={}", node()));
        assert_eq!(r.txt.len(), 3 + 64);
        assert_eq!(r.ttl_seconds, 60);
        assert!(r.instance.ends_with(SERVICE));
        assert!(r.instance.split('.').all(|label| label.len() <= 63));
        assert!(r.host.ends_with(".local."));
        assert!(!r.host.contains(&node().to_string()));
    }
}

#[test]
fn actual_family_and_port_only_and_ambiguous_interfaces_are_rejected() {
    let local = addr(3, "192.168.1.25");
    let second = addr(4, "192.168.1.26");
    let s = snap(
        7,
        10,
        vec![local, second, addr(5, "fd01::8")],
        &[
            "192.168.1.25:47013",
            "[::]:0",
            "192.168.1.26:0",
            "127.0.0.1:9876",
        ],
    );
    let out = plan_at(true, 7, 10, Some(&s));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].port, 47013);
    assert_eq!(out[0].address, local.ip);
    let conflicting = snap(
        7,
        10,
        vec![
            local,
            LocalAddress {
                category: NetworkCategory::Public,
                ..local
            },
        ],
        &["0.0.0.0:8888"],
    );
    assert!(plan_at(true, 7, 10, Some(&conflicting)).is_empty());
    let duplicate = snap(
        7,
        10,
        vec![local, LocalAddress { index: 4, ..local }],
        &["0.0.0.0:8888"],
    );
    assert!(plan_at(true, 7, 10, Some(&duplicate)).is_empty());
    let scoped = snap(7, 10, vec![addr(5, "fd01::8")], &["[::%6]:47013"]);
    assert!(plan_at(true, 7, 10, Some(&scoped)).is_empty());
    let no_bound = snap(7, 10, vec![local], &[]);
    assert!(plan_at(true, 7, 10, Some(&no_bound)).is_empty());
}

#[test]
fn network_rebind_and_disable_withdraw_old_records_before_new_short_ttl() {
    let s = snap(5, 10, vec![addr(3, "192.168.1.25")], &["0.0.0.0:44001"]);
    let old = plan_at(true, 5, 10, Some(&s));
    let previous = Registered {
        epoch: 5,
        records: old.clone(),
        refreshed_at: Duration::from_secs(10),
    };
    let stale = plan_at(true, 6, 12, Some(&s));
    assert!(stale.is_empty());
    let t = transition(&previous, 6, Duration::from_secs(12), &stale);
    assert_eq!(t.goodbye.len(), 1);
    assert_eq!(t.goodbye[0].ttl_seconds, 0);
    assert!(t.register.is_empty());
    let changed = snap(6, 13, vec![addr(4, "192.168.1.26")], &["0.0.0.0:44002"]);
    let new = plan_at(true, 6, 13, Some(&changed));
    let t = transition(&previous, 6, Duration::from_secs(13), &new);
    assert_eq!(t.goodbye[0].address, old[0].address);
    assert_eq!(t.register[0].port, 44002);
    assert_eq!(t.register[0].txt, old[0].txt);
    assert_ne!(t.register[0].instance, old[0].instance);
    let off = transition(&previous, 5, Duration::from_secs(14), &[]);
    assert_eq!(off.goodbye[0].ttl_seconds, 0);
    assert!(off.register.is_empty() && off.refresh.is_empty());
    // Even unchanged records are removed/re-registered after an epoch shift.
    let t = transition(&previous, 6, Duration::from_secs(14), &old);
    assert_eq!(t.goodbye.len(), 1);
    assert_eq!(t.register, old);
}

#[test]
fn refresh_requires_fresh_same_epoch_plan_and_bounds() {
    let s = snap(8, 10, vec![addr(3, "192.168.1.25")], &["0.0.0.0:44001"]);
    let old = plan_at(true, 8, 10, Some(&s));
    let previous = Registered {
        epoch: 8,
        records: old.clone(),
        refreshed_at: Duration::from_secs(10),
    };
    let fresh = snap(8, 40, s.local.clone(), &["0.0.0.0:44001"]);
    let wanted = plan_at(true, 8, 40, Some(&fresh));
    assert!(transition(&previous, 8, Duration::from_secs(39), &old)
        .refresh
        .is_empty());
    assert_eq!(
        transition(&previous, 8, Duration::from_secs(40), &wanted).refresh,
        old
    );
    let stale = plan_at(true, 8, 40, Some(&s));
    assert!(transition(&previous, 8, Duration::from_secs(40), &stale)
        .refresh
        .is_empty());
    let backwards = transition(&previous, 7, Duration::from_secs(40), &old);
    assert_eq!(backwards.goodbye[0].ttl_seconds, 0);
    assert!(backwards.register.is_empty() && backwards.refresh.is_empty());
    let wrong_clock = transition(&previous, 8, Duration::from_secs(9), &old);
    assert_eq!(wrong_clock.goodbye[0].ttl_seconds, 0);
    assert!(wrong_clock.register.is_empty() && wrong_clock.refresh.is_empty());
    let crowded = snap(
        9,
        20,
        (1..=17).map(|i| addr(i, &format!("10.20.0.{i}"))).collect(),
        &["0.0.0.0:44001"],
    );
    assert!(plan_at(true, 9, 20, Some(&crowded)).is_empty());
}

#[cfg(windows)]
#[path = "native.rs"]
#[allow(dead_code)]
mod native;
