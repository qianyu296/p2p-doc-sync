//! Version-3 trusted read transport: mandatory SHA-256 completion trailer.
//! Pairing schema v2 and persistent device authorization are unchanged.
//! Desktop/mobile UI and platform-protected node key adapters are separate
//! M1-03 work. Upload deliberately remains unavailable pending safe writes.
use crate::download_cancel::{
    DownloadCancelCleanupFailed, DownloadCancellation, DownloadCancelled,
};
use crate::NodeId;
use crate::{
    device_auth::{
        DeviceInfo, DevicePermissions, DeviceRegistryStore, FileOperation, PairError, PairInvite,
        PairRequest, PairingManager, StoreError,
    },
    failure_budget::FailureBudget,
    protocol::{FileEntry, PeerReachability},
    sandbox::SharedSandbox,
};
use anyhow::{anyhow, bail, Context, Result};
use iroh::Watcher;
use iroh::{
    endpoint::presets, Endpoint, EndpointAddr, RelayMap, RelayMode, RelayUrl, SecretKey,
    TransportAddr,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, AsyncWrite, AsyncWriteExt},
    sync::{broadcast, Mutex, RwLock, Semaphore},
    time::timeout,
};

pub const TRUSTED_ALPN: &[u8] = b"p2p-doc-sync/3";
const REQUEST_LIMIT: usize = 16 * 1024;
const RESPONSE_LIMIT: usize = 1024 * 1024;
const MAX_LIST_ENTRIES: usize = 10_000;
const MAX_LIST_PAGES: usize = 32;
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Pair {
        invite: String,
        label: String,
    },
    Claim {
        request_id: String,
    },
    List {
        token: String,
    },
    Download {
        token: String,
        relative_path: String,
    },
    ResumeDownload {
        token: String,
        relative_path: String,
        offset: u64,
        version: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    Waiting {
        request_id: String,
    },
    ApprovalRequired,
    Granted {
        token: String,
        device: DeviceInfo,
    },
    /// Intermediate bounded page; a final Files frame terminates the list.
    FilesPage {
        entries: Vec<FileEntry>,
    },
    Files {
        entries: Vec<FileEntry>,
    },
    FileData {
        size_bytes: u64,
    },
    ResumeFileData {
        size_bytes: u64,
        offset: u64,
        version: String,
    },
    ResumeRejected,
    FileComplete {
        sha256: String,
    },
    Error {
        message: String,
    },
}

// Only authenticated and authorized operations contribute to the in-memory
// activity snapshot. No path, token, address or cross-session identity leaks.
#[derive(Debug, Clone, Copy)]
pub struct DeviceActivityView {
    pub last_access_seconds_ago: Option<u64>,
    pub active_download_requests: usize,
}

struct DeviceActivity {
    // Unique identity for this authorization's activity entry. Holding an Arc
    // prevents pointer reuse while an old request still owns its guard.
    identity: Arc<()>,
    last_access: Instant,
    active_download_requests: usize,
}
type DeviceActivities = Arc<std::sync::Mutex<HashMap<NodeId, DeviceActivity>>>;

struct ActivityGuard {
    activities: DeviceActivities,
    peer: NodeId,
    identity: Option<Arc<()>>,
    download: bool,
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        if let Ok(mut values) = self.activities.lock() {
            if let (Some(identity), Some(value)) = (&self.identity, values.get_mut(&self.peer)) {
                if !Arc::ptr_eq(identity, &value.identity) {
                    return;
                }
                if self.download {
                    value.active_download_requests =
                        value.active_download_requests.saturating_sub(1);
                }
                value.last_access = Instant::now();
            }
        }
    }
}

/// Local owner UI only. These controls are never exposed in the wire protocol.
pub struct OwnerDeviceState {
    pairing: PairingManager,
    registry: DeviceRegistryStore,
    pairing_failures: FailureBudget<NodeId>,
    auth_failures: FailureBudget<NodeId>,
    revocations: broadcast::Sender<NodeId>,
    activities: DeviceActivities,
}

impl OwnerDeviceState {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        Ok(Self {
            pairing: PairingManager::default(),
            registry: DeviceRegistryStore::open(path)?,
            pairing_failures: FailureBudget::new(256, 8, 128, Duration::from_secs(60)),
            auth_failures: FailureBudget::new(256, 8, 128, Duration::from_secs(60)),
            revocations: broadcast::channel(64).0,
            activities: Arc::new(std::sync::Mutex::new(HashMap::new())),
        })
    }
    pub fn issue_invite(&mut self) -> Result<PairInvite, StoreError> {
        if !self.registry.is_healthy() {
            return Err(StoreError::Unavailable);
        }
        let invite = self.pairing.issue(Instant::now())?;
        // Explicit local owner action starts a fresh short-lived enrollment window.
        self.pairing_failures = FailureBudget::new(256, 8, 128, Duration::from_secs(60));
        Ok(invite)
    }
    pub fn pending(&self) -> Option<PairRequest> {
        self.pairing.pending(Instant::now())
    }
    pub fn is_approved(&self, request_id: &str) -> bool {
        self.pairing.is_approved(request_id, Instant::now())
    }
    pub fn approve(&mut self, id: &str, permissions: DevicePermissions) -> Result<(), PairError> {
        self.pairing.approve(id, permissions, Instant::now())
    }
    pub fn deny(&mut self, id: &str) -> bool {
        self.pairing.deny(id)
    }
    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.registry.devices()
    }
    pub fn rename(&mut self, node_id: NodeId, label: &str) -> Result<bool, StoreError> {
        self.registry.rename(node_id, label)
    }
    pub fn activity(&self, node_id: NodeId) -> DeviceActivityView {
        self.activities
            .lock()
            .ok()
            .and_then(|values| {
                values.get(&node_id).map(|a| DeviceActivityView {
                    last_access_seconds_ago: Some(a.last_access.elapsed().as_secs()),
                    active_download_requests: a.active_download_requests,
                })
            })
            .unwrap_or(DeviceActivityView {
                last_access_seconds_ago: None,
                active_download_requests: 0,
            })
    }
    fn begin_activity(&self, peer: NodeId, op: FileOperation) -> ActivityGuard {
        let download = op == FileOperation::Download;
        let identity = self.activities.lock().ok().map(|mut values| {
            let entry = values.entry(peer).or_insert_with(|| DeviceActivity {
                identity: Arc::new(()),
                last_access: Instant::now(),
                active_download_requests: 0,
            });
            entry.last_access = Instant::now();
            if download {
                entry.active_download_requests = entry.active_download_requests.saturating_add(1);
            }
            entry.identity.clone()
        });
        ActivityGuard {
            activities: self.activities.clone(),
            peer,
            identity,
            download,
        }
    }
    pub fn revoke(&mut self, node_id: NodeId) -> Result<bool, StoreError> {
        let revoked = self.registry.revoke(node_id)?;
        let pending = self
            .pairing
            .pending(Instant::now())
            .filter(|p| p.node_id == node_id)
            .is_some_and(|p| self.pairing.deny(&p.request_id));
        if revoked || pending {
            if let Ok(mut values) = self.activities.lock() {
                values.remove(&node_id);
            }
            let _ = self.revocations.send(node_id);
        }
        Ok(revoked || pending)
    }
}

// One authenticated identity may occupy at most four of the global
// connection slots. The table only contains live connections.
type PeerSlots = Arc<std::sync::Mutex<HashMap<NodeId, usize>>>;
struct PeerSlot {
    slots: PeerSlots,
    peer: NodeId,
}
impl PeerSlot {
    fn acquire(slots: &PeerSlots, peer: NodeId) -> Option<Self> {
        let mut active = slots.lock().ok()?;
        let count = active.entry(peer).or_default();
        if *count >= 4 {
            return None;
        }
        *count += 1;
        Some(Self {
            slots: slots.clone(),
            peer,
        })
    }
}
impl Drop for PeerSlot {
    fn drop(&mut self) {
        if let Ok(mut active) = self.slots.lock() {
            if let Some(count) = active.get_mut(&self.peer) {
                *count -= 1;
                if *count == 0 {
                    active.remove(&self.peer);
                }
            }
        }
    }
}

/// Displayable public identifier; no networking or key persistence side effect.
pub fn public_node_id(key: &[u8; 32]) -> String {
    SecretKey::from_bytes(key).public().to_string()
}

/// Only explicitly configured self-hosted HTTPS relay endpoints are allowed.
pub fn validate_private_relay(value: &str) -> Result<RelayUrl> {
    let relay: RelayUrl = value.parse().context("invalid self-hosted relay URL")?;
    if relay.scheme() != "https"
        || relay.host_str().is_none()
        || !relay.username().is_empty()
        || relay.password().is_some()
        || relay.query().is_some()
        || relay.fragment().is_some()
        || relay.path() != "/"
        || RelayMode::Default.relay_map().contains(&relay)
        || RelayMode::Staging.relay_map().contains(&relay)
    {
        bail!("configure your own HTTPS relay root; public default relays are not allowed");
    }
    Ok(relay)
}

/// Validate and normalize bounded private heartbeat hints. Legacy heartbeats
/// may report online state but are not a supported v1 dialing candidate.
pub fn normalize_reachability(hints: &PeerReachability) -> Result<PeerReachability> {
    if hints.wire == 0 && hints.direct_addrs.is_empty() && hints.relay_url.is_none() {
        return Ok(PeerReachability::default());
    }
    if hints.wire != 1 || hints.direct_addrs.len() > 16 {
        bail!("invalid reachability protocol or address count");
    }
    let mut direct = Vec::new();
    for text in &hints.direct_addrs {
        let address: std::net::SocketAddr = text.parse().context("invalid direct address")?;
        if address.port() == 0
            || address.ip().is_unspecified()
            || address.ip().is_multicast()
            || address.ip().is_loopback()
        {
            bail!("invalid advertised direct address");
        }
        direct.push(address.to_string());
    }
    direct.sort();
    direct.dedup();
    let relay_url = hints
        .relay_url
        .as_deref()
        .map(validate_private_relay)
        .transpose()?
        .map(|url| url.to_string());
    Ok(PeerReachability {
        wire: 1,
        direct_addrs: direct,
        relay_url,
    })
}

fn stable_desktop_port(id: NodeId) -> u16 {
    let bytes = id.as_bytes();
    30_000 + u16::from_le_bytes([bytes[0], bytes[1]]) % 15_000
}

pub struct TrustedP2pNode {
    endpoint: Endpoint,
    allowed_relay: Option<RelayUrl>,
}

impl TrustedP2pNode {
    /// The secret must come from platform-protected, persistent storage.
    pub async fn bind(secret_key: SecretKey) -> Result<Self> {
        Self::bind_with_relay(secret_key, None).await
    }

    pub async fn bind_with_relay(secret_key: SecretKey, relay: Option<&str>) -> Result<Self> {
        Self::bind_with_preferred_port(secret_key, relay, None).await
    }

    /// The desktop uses a stable port derived from its persistent public
    /// identity, not a hard-coded global port. If occupied, use an ephemeral
    /// socket; fresh private heartbeat hints advertise the actual port.
    pub async fn bind_desktop_from_bytes(bytes: &[u8; 32], relay: Option<&str>) -> Result<Self> {
        let key = SecretKey::from_bytes(bytes);
        let port = stable_desktop_port(key.public());
        Self::bind_with_preferred_port(key, relay, Some(port)).await
    }

    async fn bind_with_preferred_port(
        secret_key: SecretKey,
        relay: Option<&str>,
        port: Option<u16>,
    ) -> Result<Self> {
        let allowed_relay = relay
            .filter(|r| !r.trim().is_empty())
            .map(validate_private_relay)
            .transpose()?;
        let relay_mode = match &allowed_relay {
            Some(url) => RelayMode::Custom(RelayMap::try_from_iter([url.as_str()])?),
            None => RelayMode::Disabled,
        };
        let builder = || {
            Endpoint::builder(presets::Minimal)
                .secret_key(secret_key.clone())
                .alpns(vec![TRUSTED_ALPN.to_vec()])
                // No default public relays or global public address lookup.
                .relay_mode(relay_mode.clone())
        };
        let endpoint = if let Some(port) = port {
            match builder()
                .bind_addr((std::net::Ipv4Addr::UNSPECIFIED, port))?
                .bind()
                .await
            {
                Ok(endpoint) => endpoint,
                Err(_) => builder()
                    .bind()
                    .await
                    .context("preferred and fallback UDP binds failed")?,
            }
        } else {
            builder().bind().await?
        };
        Ok(Self {
            endpoint,
            allowed_relay,
        })
    }

    pub async fn bind_from_bytes(bytes: &[u8; 32]) -> Result<Self> {
        Self::bind(SecretKey::from_bytes(bytes)).await
    }

    pub async fn bind_from_bytes_with_relay(bytes: &[u8; 32], relay: Option<&str>) -> Result<Self> {
        Self::bind_with_relay(SecretKey::from_bytes(bytes), relay).await
    }

    pub fn configured_relay(&self) -> Option<String> {
        self.allowed_relay.as_ref().map(ToString::to_string)
    }

    pub fn node_id(&self) -> NodeId {
        self.endpoint.id()
    }
    pub fn local_addrs(&self) -> Vec<String> {
        let mut addresses = Vec::new();
        for address in self.endpoint.bound_sockets() {
            if address.ip().is_unspecified() && address.is_ipv4() {
                addresses.extend(
                    crate::p2p::enumerate_lan_ipv4()
                        .into_iter()
                        .map(|ip| format!("{ip}:{}", address.port())),
                );
            } else if !address.ip().is_unspecified() {
                addresses.push(address.to_string());
            }
        }
        let mut seen = std::collections::HashSet::new();
        addresses.retain(|value| seen.insert(value.clone()));
        addresses.truncate(16);
        addresses
    }

    pub async fn connect_by_id(&self, id: &str, addresses: &[String]) -> Result<TrustedSession> {
        if addresses.len() > 16 {
            bail!("too many direct addresses");
        }
        let node_id: NodeId = id.parse().context("invalid peer identity")?;
        let addresses: Result<Vec<std::net::SocketAddr>, _> =
            addresses.iter().map(|a| a.parse()).collect();
        let addresses = addresses.context("invalid peer address")?;
        if addresses
            .iter()
            .any(|a| a.port() == 0 || a.ip().is_unspecified() || a.ip().is_multicast())
        {
            bail!("invalid direct address");
        }
        // Older QR payloads may contain an ephemeral desktop port. A
        // deterministic identity-derived LAN port allows migration without
        // requiring a working archive/relay. Still authenticate the node ID.
        let mut candidates = addresses.clone();
        for mut addr in addresses {
            addr.set_port(stable_desktop_port(node_id));
            if !candidates.contains(&addr) && candidates.len() < 16 {
                candidates.push(addr);
            }
        }
        self.connect(EndpointAddr::from_parts(
            node_id,
            candidates.into_iter().map(TransportAddr::Ip),
        ))
        .await
    }

    /// Snapshot current endpoint addresses without publishing to global DNS.
    /// Only a relay which is actually in the endpoint's current advertised
    /// address and the local private configuration can appear in a heartbeat.
    pub fn reachability(&self) -> PeerReachability {
        let addr = self.endpoint.addr();
        let direct_addrs = addr
            .ip_addrs()
            .filter(|a| {
                a.port() != 0
                    && !a.ip().is_unspecified()
                    && !a.ip().is_multicast()
                    && !a.ip().is_loopback()
            })
            .take(16)
            .map(ToString::to_string)
            .collect();
        let connected = self.endpoint.home_relay_status().get();
        let relay_url = addr
            .relay_urls()
            .find(|r| {
                Some(*r) == self.allowed_relay.as_ref()
                    && connected
                        .iter()
                        .any(|status| status.is_connected() && status.url() == *r)
            })
            .map(ToString::to_string);
        PeerReachability {
            wire: 1,
            direct_addrs,
            relay_url,
        }
    }

    pub async fn connect_by_reachability(
        &self,
        id: &str,
        hints: &PeerReachability,
    ) -> Result<TrustedSession> {
        let normalized = normalize_reachability(hints)?;
        if normalized.wire != 1 {
            bail!("peer has no current compatible address hints");
        }
        let node_id = id.parse::<NodeId>().context("invalid peer identity")?;
        let mut addrs: Vec<TransportAddr> = normalized
            .direct_addrs
            .iter()
            .map(|address| address.parse().map(TransportAddr::Ip))
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(url) = normalized.relay_url {
            let relay = validate_private_relay(&url)?;
            if self.allowed_relay.as_ref() == Some(&relay) {
                addrs.push(TransportAddr::Relay(relay));
            }
        }
        if addrs.is_empty() {
            bail!("no current direct address or matching private relay");
        }
        self.connect(EndpointAddr::from_parts(node_id, addrs)).await
    }

    pub fn node_addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    pub async fn close(&self) {
        self.endpoint.close().await;
    }

    /// Explicitly tell iroh after an app resumes or the platform reports a
    /// network change. The endpoint keeps its protected identity.
    pub async fn network_changed(&self) {
        self.endpoint.network_change().await;
    }

    pub async fn connect(&self, addr: EndpointAddr) -> Result<TrustedSession> {
        if addr
            .relay_urls()
            .any(|url| Some(url) != self.allowed_relay.as_ref())
        {
            bail!("peer advertises a relay that is not locally configured");
        }
        let conn = timeout(
            Duration::from_secs(15),
            self.endpoint.connect(addr, TRUSTED_ALPN),
        )
        .await
        .context("trusted connection timeout")??;
        Ok(TrustedSession { conn })
    }

    pub async fn serve(
        &self,
        sandbox: Arc<RwLock<Option<SharedSandbox>>>,
        owner: Arc<Mutex<OwnerDeviceState>>,
    ) {
        let connection_slots = Arc::new(Semaphore::new(64));
        let stream_slots = Arc::new(Semaphore::new(128));
        let peer_slots: PeerSlots = Arc::new(std::sync::Mutex::new(HashMap::new()));
        while let Some(incoming) = self.endpoint.accept().await {
            let Ok(connection_slot) = connection_slots.clone().try_acquire_owned() else {
                // Do not accumulate arbitrary pending handshakes.
                drop(incoming);
                continue;
            };
            let sandbox = sandbox.clone();
            let owner = owner.clone();
            let streams = stream_slots.clone();
            let peer_slots = peer_slots.clone();
            tokio::spawn(async move {
                let _connection_slot = connection_slot;
                let Ok(Ok(conn)) = timeout(HEADER_TIMEOUT, incoming).await else {
                    return;
                };
                // Identity comes from the authenticated QUIC transport.
                let peer = conn.remote_id();
                let Some(_peer_slot) = PeerSlot::acquire(&peer_slots, peer) else {
                    conn.close(0u32.into(), b"too many connections for peer");
                    return;
                };
                let connection_streams = Arc::new(Semaphore::new(8));
                let mut revoked = owner.lock().await.revocations.subscribe();
                loop {
                    let incoming = tokio::select! {
                        event=revoked.recv()=>match event {
                            Ok(id) if id==peer => {conn.close(0u32.into(),b"device authorization revoked");break;}
                            Ok(_)=>continue,
                            Err(_)=>{conn.close(0u32.into(),b"authorization update missed");break;}
                        },
                        accepted=timeout(Duration::from_secs(60),conn.accept_bi())=>accepted,
                    };
                    let (mut send, mut recv) = match incoming {
                        Ok(Ok(pair)) => pair,
                        Ok(Err(_)) => break,
                        Err(_) if connection_streams.available_permits() == 8 => {
                            conn.close(0u32.into(), b"idle timeout");
                            break;
                        }
                        Err(_) => continue,
                    };
                    let Ok(per_connection_slot) = connection_streams.clone().try_acquire_owned()
                    else {
                        let _ = send.finish();
                        continue;
                    };
                    let Ok(slot) = streams.clone().try_acquire_owned() else {
                        let _ = send.finish();
                        continue;
                    };
                    let sandbox = sandbox.clone();
                    let owner = owner.clone();
                    tokio::spawn(async move {
                        let _slot = slot;
                        let _per_connection_slot = per_connection_slot;
                        // No request bodies, paths, token or pairing code are logged.
                        let _ = handle(&mut send, &mut recv, peer, &sandbox, &owner).await;
                        let _ = send.finish();
                    });
                }
            });
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectedPath {
    DirectIp,
    PrivateRelay,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct PathObservation {
    pub first: SelectedPath,
    pub last: SelectedPath,
    pub observed_direct: bool,
    pub observed_relay: bool,
    pub samples: u32,
    pub last_rtt_ms: Option<u64>,
}
impl PathObservation {
    fn new() -> Self {
        Self {
            first: SelectedPath::Unknown,
            last: SelectedPath::Unknown,
            observed_direct: false,
            observed_relay: false,
            samples: 0,
            last_rtt_ms: None,
        }
    }

    fn sample(&mut self, conn: &iroh::endpoint::Connection) {
        let paths = conn.paths();
        let selected = paths.iter().find(|path| path.is_selected());
        let (path, rtt) = match selected {
            Some(path) if path.is_relay() => (SelectedPath::PrivateRelay, Some(path.rtt())),
            Some(path) if path.is_ip() => (SelectedPath::DirectIp, Some(path.rtt())),
            _ => (SelectedPath::Unknown, None),
        };
        if self.samples == 0 {
            self.first = path;
        }
        self.samples = self.samples.saturating_add(1);
        self.last = path;
        self.observed_direct |= path == SelectedPath::DirectIp;
        self.observed_relay |= path == SelectedPath::PrivateRelay;
        if let Some(rtt) = rtt {
            self.last_rtt_ms = Some(rtt.as_millis().min(u64::MAX as u128) as u64);
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TransferReceipt {
    pub size_bytes: u64,
    pub resumed_bytes: u64,
    pub sha256: String,
    pub elapsed_ms: u64,
    pub transport: PathObservation,
}

/// Written bytes of the current snapshot, not a verified file receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DownloadPhase {
    Receiving = 0,
    Verifying = 1,
    Published = 2,
}
#[derive(Debug, Clone, Copy)]
pub struct DownloadProgress {
    pub written_bytes: u64,
    pub total_bytes: u64,
    pub resumed_bytes: u64,
    pub phase: DownloadPhase,
}

pub struct TrustedSession {
    conn: iroh::endpoint::Connection,
}

struct LockedDownload<'a> {
    token: &'a str,
    relative_path: &'a str,
    destination: &'a Path,
    cache: &'a Arc<crate::resume_cache::ResumeCache>,
    control: &'a DownloadCancellation,
    started: Instant,
}

pub enum ClaimResult {
    Waiting,
    Granted { token: String, device: DeviceInfo },
}

impl TrustedSession {
    pub async fn request_pair(&self, invite: &str, label: &str) -> Result<String> {
        match self
            .exchange(Request::Pair {
                invite: invite.to_owned(),
                label: label.to_owned(),
            })
            .await?
        {
            Response::Waiting { request_id } => Ok(request_id),
            Response::Error { message } => Err(anyhow!(message)),
            _ => bail!("unexpected pairing response"),
        }
    }

    pub async fn claim(&self, request_id: &str) -> Result<ClaimResult> {
        match self
            .exchange(Request::Claim {
                request_id: request_id.to_owned(),
            })
            .await?
        {
            Response::ApprovalRequired => Ok(ClaimResult::Waiting),
            Response::Granted { token, device } => Ok(ClaimResult::Granted { token, device }),
            Response::Error { message } => Err(anyhow!(message)),
            _ => bail!("unexpected claim response"),
        }
    }

    pub async fn list(&self, token: &str) -> Result<Vec<FileEntry>> {
        let (mut send, mut recv) = self.conn.open_bi().await?;
        write_frame(
            &mut send,
            &Request::List {
                token: token.to_owned(),
            },
            REQUEST_LIMIT,
        )
        .await?;
        send.finish()?;
        receive_list(&mut recv).await
    }

    pub async fn list_with_observation(
        &self,
        token: &str,
    ) -> Result<(Vec<FileEntry>, PathObservation)> {
        let mut observed = PathObservation::new();
        observed.sample(&self.conn);
        let entries = self.list(token).await?;
        observed.sample(&self.conn);
        Ok((entries, observed))
    }

    pub async fn download(
        &self,
        token: &str,
        relative_path: &str,
        destination: &Path,
    ) -> Result<u64> {
        Ok(self
            .download_with_receipt(token, relative_path, destination)
            .await?
            .size_bytes)
    }

    pub async fn download_with_receipt(
        &self,
        token: &str,
        relative_path: &str,
        destination: &Path,
    ) -> Result<TransferReceipt> {
        let started = Instant::now();
        let mut transport = PathObservation::new();
        transport.sample(&self.conn);
        let (mut send, mut recv) = self.conn.open_bi().await?;
        write_frame(
            &mut send,
            &Request::Download {
                token: token.to_owned(),
                relative_path: relative_path.to_owned(),
            },
            REQUEST_LIMIT,
        )
        .await?;
        send.finish()?;
        let size = match read_frame::<Response>(&mut recv, RESPONSE_LIMIT).await? {
            Response::FileData { size_bytes } => size_bytes,
            Response::Error { message } => bail!(message),
            _ => bail!("unexpected file response"),
        };
        let directory = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        tokio::fs::create_dir_all(directory).await?;
        let directory = directory.to_path_buf();
        let (stage, handle) = tokio::task::spawn_blocking(move || {
            let stage = tempfile::NamedTempFile::new_in(directory)?;
            let handle = stage.reopen()?;
            Ok::<_, std::io::Error>((stage, handle))
        })
        .await??;
        let mut output = tokio::fs::File::from_std(handle);
        let (received, digest) = receive_verified_file(&mut recv, &mut output, size, || {
            transport.sample(&self.conn)
        })
        .await?;
        output.sync_all().await?;
        drop(output);
        let destination = destination.to_path_buf();
        tokio::task::spawn_blocking(move || stage.persist(destination).map_err(|e| e.error))
            .await??;
        transport.sample(&self.conn);
        Ok(TransferReceipt {
            size_bytes: received,
            resumed_bytes: 0,
            sha256: digest,
            elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
            transport,
        })
    }

    /// Download with an Android app-private persistent partial cache.
    /// Do not fall back to a different source or unverified protocol here.
    pub async fn download_resumable_with_receipt(
        &self,
        token: &str,
        relative_path: &str,
        destination: &Path,
        private_cache: &Path,
    ) -> Result<TransferReceipt> {
        self.download_resumable_with_progress(
            token,
            relative_path,
            destination,
            private_cache,
            |_| {},
        )
        .await
    }

    pub async fn download_resumable_with_progress(
        &self,
        token: &str,
        relative_path: &str,
        destination: &Path,
        private_cache: &Path,
        report: impl FnMut(DownloadProgress) + Send,
    ) -> Result<TransferReceipt> {
        self.download_resumable_cancellable_with_progress(
            token,
            relative_path,
            destination,
            private_cache,
            &DownloadCancellation::new(),
            report,
        )
        .await
    }

    /// Cancellable local API. The network protocol and authenticated digest
    /// remain identical to the existing resumable API. Only this job's
    /// locked private scope is cleared on explicit cancellation.
    pub async fn download_resumable_cancellable_with_progress(
        &self,
        token: &str,
        relative_path: &str,
        destination: &Path,
        private_cache: &Path,
        control: &DownloadCancellation,
        report: impl FnMut(DownloadProgress) + Send,
    ) -> Result<TransferReceipt> {
        use crate::resume_cache::ResumeCache;
        let started = Instant::now();
        let directory = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let opened = async {
            control.check()?;
            tokio::fs::create_dir_all(directory).await?;
            control.check()?;
            let destination_parent = directory.to_path_buf();
            let root = private_cache.to_path_buf();
            let node = self.conn.remote_id().to_string();
            let credential = token.to_owned();
            let path = relative_path.to_owned();
            // Do not select/drop a filesystem task on cancellation: it can
            // acquire the scope or create files after its join handle drops.
            tokio::task::spawn_blocking(move || {
                ResumeCache::open_for_download(
                    &root,
                    &node,
                    &credential,
                    &path,
                    &destination_parent,
                )
            })
            .await?
        }
        .await;

        let cache = match opened {
            Ok(cache) => Arc::new(cache),
            Err(error) => {
                // No acquired scope means no new staging owned by this job.
                return Err(if control.cancellation_won_failure() {
                    DownloadCancelled.into()
                } else {
                    error
                });
            }
        };

        let result = self
            .download_in_locked_cache(
                LockedDownload {
                    token,
                    relative_path,
                    destination,
                    cache: &cache,
                    control,
                    started,
                },
                report,
            )
            .await;
        match result {
            Ok(receipt) => {
                control.finish();
                Ok(receipt)
            }
            Err(error) => {
                // A failure and cancellation contend at the same state gate.
                // If cancel won, close and clear the exact scope while still
                // holding its lock, and wait for the blocking work to finish.
                if control.cancellation_won_failure() {
                    match tokio::task::spawn_blocking(move || cache.clear()).await {
                        Ok(Ok(())) => Err(DownloadCancelled.into()),
                        _ => Err(DownloadCancelCleanupFailed.into()),
                    }
                } else {
                    // Network interruption still retains a valid private
                    // resumable prefix; publication failure preserves the
                    // destination and verified staged file.
                    Err(error)
                }
            }
        }
    }

    async fn download_in_locked_cache(
        &self,
        download: LockedDownload<'_>,
        mut report: impl FnMut(DownloadProgress) + Send,
    ) -> Result<TransferReceipt> {
        use crate::resume_cache::ResumeManifest;
        let LockedDownload {
            token,
            relative_path,
            destination,
            cache,
            control,
            started,
        } = download;
        let mut transport = PathObservation::new();
        transport.sample(&self.conn);
        for attempt in 0..2 {
            control.check()?;
            let handle = cache.clone();
            let (offset, previous) = tokio::task::spawn_blocking(move || handle.load()).await??;
            control.check()?;
            let (mut send, mut recv) = control
                .network(async { Ok(self.conn.open_bi().await?) })
                .await?;
            let request = Request::ResumeDownload {
                token: token.to_owned(),
                relative_path: relative_path.to_owned(),
                offset,
                version: if offset > 0 {
                    previous.as_ref().map(|m| m.version.clone())
                } else {
                    None
                },
            };
            if let Err(error) = control
                .network(write_frame(&mut send, &request, REQUEST_LIMIT))
                .await
            {
                // Noq SendStream::Drop otherwise finishes a partial request.
                // Reset this stream only; never close the shared endpoint.
                let _ = send.reset(0u32.into());
                return Err(error);
            }
            send.finish()?;
            let response = control
                .network(read_frame::<Response>(&mut recv, RESPONSE_LIMIT))
                .await?;
            let (size, version) = match response {
                Response::ResumeFileData {
                    size_bytes,
                    offset: returned,
                    version,
                } if returned == offset && size_bytes >= offset => (size_bytes, version),
                Response::ResumeRejected if offset > 0 && attempt == 0 => {
                    drop(recv);
                    let handle = cache.clone();
                    tokio::task::spawn_blocking(move || handle.clear()).await??;
                    continue;
                }
                Response::Error { message } => {
                    let handle = cache.clone();
                    tokio::task::spawn_blocking(move || handle.clear()).await??;
                    bail!(message);
                }
                _ => {
                    let handle = cache.clone();
                    tokio::task::spawn_blocking(move || handle.clear()).await??;
                    bail!("unexpected resumable file response");
                }
            };
            control.check()?;
            if !crate::integrity::is_valid_sha256(&version) {
                let handle = cache.clone();
                tokio::task::spawn_blocking(move || handle.clear()).await??;
                bail!("invalid peer snapshot version");
            }
            const MAX_MOBILE_DOWNLOAD_BYTES: u64 = 10 * 1024 * 1024 * 1024;
            if size > MAX_MOBILE_DOWNLOAD_BYTES {
                bail!("file exceeds mobile transfer limit");
            }
            let manifest = ResumeManifest::new(version, size)?;
            if offset > 0 && previous.as_ref() != Some(&manifest) {
                drop(recv);
                let handle = cache.clone();
                tokio::task::spawn_blocking(move || handle.clear()).await??;
                continue;
            }
            let handle = cache.clone();
            let handle =
                tokio::task::spawn_blocking(move || handle.prepare(&manifest, offset)).await??;
            // The blocking prepare has returned and owns no pending writes.
            // A cancellation that happened during prepare is handled by the
            // outer scope cleanup after this handle is dropped.
            control.check()?;
            let mut output = tokio::fs::File::from_std(handle);
            report(DownloadProgress {
                written_bytes: offset,
                total_bytes: size,
                resumed_bytes: offset,
                phase: if offset == size {
                    DownloadPhase::Verifying
                } else {
                    DownloadPhase::Receiving
                },
            });
            let verified = receive_resume_body(
                &mut recv,
                &mut output,
                size,
                offset,
                control,
                |written_bytes| {
                    transport.sample(&self.conn);
                    if !control.is_cancelled() {
                        report(DownloadProgress {
                            written_bytes,
                            total_bytes: size,
                            resumed_bytes: offset,
                            phase: if written_bytes == size {
                                DownloadPhase::Verifying
                            } else {
                                DownloadPhase::Receiving
                            },
                        });
                    }
                },
            )
            .await;
            // The receive stream stops on Drop even on a cancelled read.
            drop(recv);
            match verified {
                Err(error) => {
                    // Wait for any buffered file write before releasing its
                    // handle and the cache lease. Cancellation clears staged
                    // bytes; a normal interruption retains the valid prefix.
                    let _ = output.flush().await;
                    drop(output);
                    return Err(error);
                }
                Ok(None) => {
                    drop(output);
                    let handle = cache.clone();
                    tokio::task::spawn_blocking(move || handle.clear()).await??;
                    if offset > 0 && attempt == 0 {
                        continue;
                    }
                    bail!("peer file SHA-256 or completion check failed");
                }
                Ok(Some(digest)) => {
                    // File synchronization is not a cancellable future. Wait
                    // for it and close the handle, then let cancellation and
                    // atomic verified publication contend at one exact gate.
                    output.sync_all().await?;
                    drop(output);
                    let dest = destination.to_path_buf();
                    let handle = cache.clone();
                    let commit = control.clone();
                    tokio::task::spawn_blocking(move || {
                        commit.begin_publish()?;
                        handle.publish(&dest)
                    })
                    .await??;
                    transport.sample(&self.conn);
                    report(DownloadProgress {
                        written_bytes: size,
                        total_bytes: size,
                        resumed_bytes: offset,
                        phase: DownloadPhase::Published,
                    });
                    return Ok(TransferReceipt {
                        size_bytes: size,
                        resumed_bytes: offset,
                        sha256: digest,
                        elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                        transport,
                    });
                }
            }
        }
        bail!("peer snapshot changed; retry download")
    }

    async fn exchange(&self, req: Request) -> Result<Response> {
        let (mut send, mut recv) = self.conn.open_bi().await?;
        write_frame(&mut send, &req, REQUEST_LIMIT).await?;
        send.finish()?;
        read_frame(&mut recv, RESPONSE_LIMIT).await
    }
}

/// A destination is publishable only after exactly the declared bytes and
/// mandatory authenticated completion digest have been independently checked.
async fn receive_verified_file<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    recv: &mut R,
    output: &mut W,
    size: u64,
    sample: impl FnMut(),
) -> Result<(u64, String)> {
    let (received, digest) =
        crate::p2p::copy_download_body_with_sample(recv, output, size, sample).await?;
    let expected = crate::integrity::sha256_hex(&digest);
    match read_frame::<Response>(recv, RESPONSE_LIMIT).await? {
        Response::FileComplete { sha256 }
            if crate::integrity::is_valid_sha256(&sha256) && sha256 == expected => {}
        _ => bail!("P2P SHA-256 verification failed"),
    }
    let mut extra = [0u8; 1];
    if timeout(HEADER_TIMEOUT, recv.read(&mut extra)).await?? != 0 {
        bail!("unexpected bytes after file completion");
    }
    Ok((received, expected))
}

/// None means definite integrity failure (clear cached data). Transport
/// interruption returns Err so a bounded valid partial can be resumed.
async fn receive_resume_body<
    R: AsyncRead + Unpin,
    F: AsyncRead + AsyncWrite + AsyncSeek + Unpin,
>(
    recv: &mut R,
    output: &mut F,
    size: u64,
    offset: u64,
    control: &DownloadCancellation,
    mut sample: impl FnMut(u64),
) -> Result<Option<String>> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut prefix = offset;
    while prefix > 0 {
        control.check()?;
        let want = prefix.min(buffer.len() as u64) as usize;
        output.read_exact(&mut buffer[..want]).await?;
        control.check()?;
        hash.update(&buffer[..want]);
        prefix -= want as u64;
    }
    // Tokio File may buffer read-ahead; explicitly place the write cursor.
    control.check()?;
    output.seek(std::io::SeekFrom::Start(offset)).await?;
    control.check()?;
    let mut remaining = size - offset;
    let mut first = true;
    while remaining > 0 {
        control.check()?;
        let want = remaining.min(buffer.len() as u64) as usize;
        // Sender must hash the skipped prefix before its first suffix byte.
        let wait = if first && offset > 0 {
            Duration::from_secs(300)
        } else {
            Duration::from_secs(60)
        };
        let count = control
            .network(async { Ok(timeout(wait, recv.read(&mut buffer[..want])).await??) })
            .await?;
        if count == 0 {
            bail!("resumable transfer interrupted");
        }
        first = false;
        hash.update(&buffer[..count]);
        // Never cancel a file write future mid-flight.
        output.write_all(&buffer[..count]).await?;
        control.check()?;
        remaining -= count as u64;
        sample(size - remaining);
        control.check()?;
    }
    control.check()?;
    output.flush().await?;
    control.check()?;
    let expected = crate::integrity::sha256_hex(&hash.finalize().into());
    let wait = if offset > 0 && size == offset {
        Duration::from_secs(300)
    } else {
        HEADER_TIMEOUT
    };
    let complete = control
        .network(read_frame_with_timeout::<Response>(
            recv,
            RESPONSE_LIMIT,
            wait,
        ))
        .await?;
    if !matches!(complete,Response::FileComplete{sha256} if crate::integrity::is_valid_sha256(&sha256) && sha256==expected)
    {
        return Ok(None);
    }
    let mut extra = [0u8; 1];
    if control
        .network(async { Ok(timeout(HEADER_TIMEOUT, recv.read(&mut extra)).await??) })
        .await?
        != 0
    {
        return Ok(None);
    }
    control.check()?;
    Ok(Some(expected))
}

async fn check_file_auth(
    owner: &Mutex<OwnerDeviceState>,
    peer: NodeId,
    token: &str,
    op: FileOperation,
) -> Result<ActivityGuard, Response> {
    let mut state = owner.lock().await;
    if state.registry.authorize(peer, token, op) {
        return Ok(state.begin_activity(peer, op));
    }
    let limited = state.auth_failures.record_failure(peer, Instant::now());
    let count = state.auth_failures.window_failures();
    drop(state);
    if count >= 8 && count.is_power_of_two() {
        tracing::warn!(
            failed_requests = count,
            "P2P authorization failures in current window"
        );
    }
    if limited {
        // Stream slots bound outstanding delays; never sleep holding owner lock.
        tokio::time::sleep(Duration::from_millis(200)).await;
        Err(error("too many failed authorization attempts; retry later"))
    } else {
        Err(error("unauthorized device or operation"))
    }
}

async fn handle<S: AsyncWrite + Unpin, R: AsyncRead + Unpin>(
    send: &mut S,
    recv: &mut R,
    peer: NodeId,
    sandbox: &RwLock<Option<SharedSandbox>>,
    owner: &Arc<Mutex<OwnerDeviceState>>,
) -> Result<()> {
    let request: Request = read_frame(recv, REQUEST_LIMIT).await?;
    let response = match request {
        Request::Pair { invite, label } => {
            let mut state = owner.lock().await;
            let now = Instant::now();
            let valid_invite = state.pairing.matches_invite(&invite, now);
            let limited = if valid_invite {
                state.pairing_failures.limited_known_key(&peer, now)
            } else {
                state.pairing_failures.limited(&peer, now)
            };
            if limited {
                error("too many pairing attempts; retry later")
            } else if !state.registry.is_healthy() {
                error("authorization unavailable")
            } else {
                match state.pairing.request(&invite, peer, &label, Instant::now()) {
                    Ok(request) => Response::Waiting {
                        request_id: request.request_id,
                    },
                    Err(_) => {
                        state.pairing_failures.record_failure(peer, Instant::now());
                        error("pairing invitation invalid or expired")
                    }
                }
            }
        }
        Request::Claim { request_id } => {
            let mut state = owner.clone().lock_owned().await;
            // Registry atomic write/fsync can block. Keep the exclusive owner
            // guard inside the blocking task through durable claim completion.
            tokio::task::spawn_blocking(move || {
                let matching_pending = state
                    .pairing
                    .pending(Instant::now())
                    .is_some_and(|p| p.node_id == peer && p.request_id == request_id);
                if !matching_pending && state.pairing_failures.limited(&peer, Instant::now()) {
                    return error("too many pairing attempts; retry later");
                }
                let OwnerDeviceState {
                    pairing, registry, ..
                } = &mut *state;
                match registry.claim(pairing, &request_id, peer, Instant::now()) {
                    Ok(grant) => Response::Granted {
                        token: grant.token,
                        device: grant.device,
                    },
                    Err(StoreError::Pair(PairError::ApprovalRequired)) => {
                        Response::ApprovalRequired
                    }
                    Err(_) => {
                        state.pairing_failures.record_failure(peer, Instant::now());
                        error("pairing claim rejected")
                    }
                }
            })
            .await?
        }

        Request::List { token } => {
            let _activity = match check_file_auth(owner, peer, &token, FileOperation::List).await {
                Ok(activity) => activity,
                Err(response) => return write_frame(send, &response, RESPONSE_LIMIT).await,
            };
            if let Some(sb) = sandbox.read().await.as_ref().cloned() {
                match tokio::task::spawn_blocking(move || list_safely(&sb)).await? {
                    Ok(entries) => match list_pages(entries) {
                        Ok(pages) => {
                            for page in pages {
                                if !owner.lock().await.registry.authorize(
                                    peer,
                                    &token,
                                    FileOperation::List,
                                ) {
                                    write_frame(
                                        send,
                                        &error("device authorization revoked"),
                                        RESPONSE_LIMIT,
                                    )
                                    .await?;
                                    return Ok(());
                                }
                                write_frame(send, &page, RESPONSE_LIMIT).await?;
                            }
                            return Ok(());
                        }
                        Err(_) => error("shared directory listing byte limit reached"),
                    },
                    Err(_) => error("cannot list shared directory"),
                }
            } else {
                error("shared directory not configured")
            }
        }
        request @ (Request::Download { .. } | Request::ResumeDownload { .. }) => {
            let (token, relative_path, resume) = match request {
                Request::Download {
                    token,
                    relative_path,
                } => (token, relative_path, None),
                Request::ResumeDownload {
                    token,
                    relative_path,
                    offset,
                    version,
                } => (token, relative_path, Some((offset, version))),
                _ => unreachable!(),
            };
            let _activity =
                match check_file_auth(owner, peer, &token, FileOperation::Download).await {
                    Ok(activity) => activity,
                    Err(response) => return write_frame(send, &response, RESPONSE_LIMIT).await,
                };
            if let Some(sb) = sandbox.read().await.as_ref().cloned() {
                send_verified_p2p_file(send, owner, peer, &token, sb, relative_path, resume)
                    .await?;
                return Ok(());
            } else {
                error("shared directory not configured")
            }
        }
    };
    write_frame(send, &response, RESPONSE_LIMIT).await
}

/// Regular and resumable downloads share one authorization and hashing path.
/// Resume rehashes the skipped prefix from the same open file; only the suffix
/// is sent, and the full-content digest remains mandatory.
async fn send_verified_p2p_file<S: AsyncWrite + Unpin>(
    send: &mut S,
    owner: &Arc<Mutex<OwnerDeviceState>>,
    peer: NodeId,
    token: &str,
    sb: SharedSandbox,
    relative_path: String,
    resume: Option<(u64, Option<String>)>,
) -> Result<()> {
    if !crate::sandbox::desktop_share_eligible(&relative_path) {
        return write_frame(send, &error("file not found or forbidden"), RESPONSE_LIMIT).await;
    }
    let need_version = resume.is_some();
    let path = relative_path.clone();
    let opened = tokio::task::spawn_blocking(move || -> Result<_> {
        let file = sb.open_read(&path)?;
        let meta = file.metadata()?;
        let version = if need_version {
            Some(crate::integrity::file_snapshot_version(&path, &file)?)
        } else {
            None
        };
        Ok((file, meta, version))
    })
    .await?;
    let (opened, metadata, version) = match opened {
        Ok(opened) => opened,
        Err(_) => {
            return write_frame(send, &error("file not found or forbidden"), RESPONSE_LIMIT).await
        }
    };
    if !metadata.is_file() {
        return write_frame(send, &error("file not found or forbidden"), RESPONSE_LIMIT).await;
    }
    let size = metadata.len();
    let offset = if let Some((offset, requested_version)) = resume {
        let version = version.as_ref().expect("version for resume");
        if offset > size || (offset > 0 && requested_version.as_deref() != Some(version.as_str())) {
            return write_frame(send, &Response::ResumeRejected, RESPONSE_LIMIT).await;
        }
        write_frame(
            send,
            &Response::ResumeFileData {
                size_bytes: size,
                offset,
                version: version.clone(),
            },
            RESPONSE_LIMIT,
        )
        .await?;
        offset
    } else {
        write_frame(
            send,
            &Response::FileData { size_bytes: size },
            RESPONSE_LIMIT,
        )
        .await?;
        0
    };
    let mut file = tokio::fs::File::from_std(opened).take(size);
    let mut hash = Sha256::new();
    let mut prefix = offset;
    let mut suffix = size - offset;
    let source_modified = metadata.modified().ok();
    let mut buffer = vec![0u8; 64 * 1024];
    while prefix != 0 || suffix != 0 {
        if !owner
            .lock()
            .await
            .registry
            .authorize(peer, token, FileOperation::Download)
        {
            bail!("device authorization revoked");
        }
        let skipped = prefix != 0;
        let remaining = if skipped { &mut prefix } else { &mut suffix };
        let want = (*remaining).min(buffer.len() as u64) as usize;
        let n = timeout(Duration::from_secs(60), file.read(&mut buffer[..want])).await??;
        if n == 0 {
            bail!("source file changed during transfer");
        }
        hash.update(&buffer[..n]);
        if !skipped {
            timeout(Duration::from_secs(60), send.write_all(&buffer[..n])).await??;
        }
        *remaining -= n as u64;
    }
    let after = file.get_ref().metadata().await?;
    if after.len() != size || source_modified != after.modified().ok() {
        bail!("source changed during transfer");
    }
    if let Some(version) = version {
        let file = file.into_inner().into_std().await;
        let after_version = tokio::task::spawn_blocking(move || {
            crate::integrity::file_snapshot_version(&relative_path, &file)
        })
        .await??;
        if version != after_version {
            bail!("source snapshot changed during transfer");
        }
    }
    if !owner
        .lock()
        .await
        .registry
        .authorize(peer, token, FileOperation::Download)
    {
        bail!("device authorization revoked");
    }
    let sha256 = crate::integrity::sha256_hex(&hash.finalize().into());
    write_frame(send, &Response::FileComplete { sha256 }, RESPONSE_LIMIT).await
}

fn error(message: &str) -> Response {
    Response::Error {
        message: message.to_owned(),
    }
}

async fn read_frame<T: DeserializeOwned>(
    reader: &mut (impl AsyncRead + Unpin),
    limit: usize,
) -> Result<T> {
    read_frame_with_timeout(reader, limit, HEADER_TIMEOUT).await
}

async fn read_frame_with_timeout<T: DeserializeOwned>(
    reader: &mut (impl AsyncRead + Unpin),
    limit: usize,
    wait: Duration,
) -> Result<T> {
    timeout(wait, async {
        let mut length = [0_u8; 4];
        reader.read_exact(&mut length).await?;
        let length = u32::from_be_bytes(length) as usize;
        if length > limit {
            bail!("frame exceeds limit");
        }
        let mut bytes = vec![0_u8; length];
        reader.read_exact(&mut bytes).await?;
        Ok(serde_json::from_slice(&bytes)?)
    })
    .await
    .context("trusted request header timed out")?
}

async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
    limit: usize,
) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > limit {
        bail!("frame exceeds limit");
    }
    timeout(HEADER_TIMEOUT, async {
        writer
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .await?;
        writer.write_all(&bytes).await?;
        writer.flush().await?;
        Ok(())
    })
    .await
    .context("trusted frame write timed out")?
}

fn list_safely(sb: &SharedSandbox) -> Result<Vec<FileEntry>> {
    let mut entries = crate::p2p::list_desktop_sandbox(sb, MAX_LIST_ENTRIES)?;
    entries.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(entries)
}

/// Bound each JSON frame by exactly serialized entry lengths plus conservative
/// wrapper/comma overhead. Never return a successful truncated directory.
fn list_pages(entries: Vec<FileEntry>) -> Result<Vec<Response>> {
    let mut frames = Vec::new();
    let mut batch = Vec::new();
    let mut bytes = 64;
    for entry in entries {
        let entry_bytes = serde_json::to_vec(&entry)?.len() + 1;
        if entry_bytes + 64 > RESPONSE_LIMIT {
            bail!("listing entry exceeds page limit");
        }
        if bytes + entry_bytes > RESPONSE_LIMIT {
            frames.push(Response::FilesPage {
                entries: std::mem::take(&mut batch),
            });
            bytes = 64;
            if frames.len() >= MAX_LIST_PAGES {
                bail!("directory listing byte limit reached");
            }
        }
        bytes += entry_bytes;
        batch.push(entry);
    }
    frames.push(Response::Files { entries: batch });
    Ok(frames)
}

async fn receive_list(reader: &mut (impl AsyncRead + Unpin)) -> Result<Vec<FileEntry>> {
    let mut result = Vec::new();
    for _ in 0..MAX_LIST_PAGES {
        let (entries, complete) = match read_frame::<Response>(reader, RESPONSE_LIMIT).await? {
            Response::FilesPage { entries } if !entries.is_empty() => (entries, false),
            Response::Files { entries } => (entries, true),
            Response::Error { message } => bail!(message),
            _ => bail!("unexpected listing response"),
        };
        if result.len() + entries.len() > MAX_LIST_ENTRIES {
            bail!("directory entry count exceeds limit");
        }
        result.extend(entries);
        if complete {
            let mut extra = [0u8; 1];
            if timeout(HEADER_TIMEOUT, reader.read(&mut extra)).await?? != 0 {
                bail!("extra directory listing bytes");
            }
            return Ok(result);
        }
    }
    bail!("directory listing did not complete")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;

    #[test]
    fn custom_relay_requires_explicit_https_and_rejects_builtin_public_relays() {
        assert!(validate_private_relay("https://relay.example.test").is_ok());
        for invalid in [
            "http://relay.example.test",
            "https://user:pass@relay.example.test",
            "https://relay.example.test/?token=x",
            "https://relay.example.test/path",
            "not a url",
        ] {
            assert!(validate_private_relay(invalid).is_err(), "{invalid}");
        }
        for public in RelayMode::Default.relay_map().urls::<Vec<_>>() {
            assert!(validate_private_relay(public.as_str()).is_err());
        }
    }
    #[test]
    fn private_heartbeat_hints_are_bounded_and_legacy_not_dialable() {
        let good = PeerReachability {
            wire: 1,
            direct_addrs: vec!["192.168.1.20:4321".into(), "192.168.1.20:4321".into()],
            relay_url: Some("https://relay.example.test".into()),
        };
        let normalized = normalize_reachability(&good).unwrap();
        assert_eq!(normalized.direct_addrs, vec!["192.168.1.20:4321"]);
        assert_eq!(
            normalized.relay_url.as_deref(),
            Some("https://relay.example.test/")
        );
        for bad in [
            "www.example.test:1234",
            "0.0.0.0:12",
            "127.0.0.1:12",
            "224.0.0.1:1",
            "192.168.1.20:0",
        ] {
            let bogus = PeerReachability {
                direct_addrs: vec![bad.into()],
                ..good.clone()
            };
            assert!(normalize_reachability(&bogus).is_err(), "{bad}");
        }
        assert!(normalize_reachability(&PeerReachability {
            wire: 2,
            ..good.clone()
        })
        .is_err());
        assert!(normalize_reachability(&PeerReachability {
            direct_addrs: vec!["192.168.1.20:4321".into(); 17],
            ..good.clone()
        })
        .is_err());
        assert!(normalize_reachability(&PeerReachability {
            relay_url: Some("http://evil.test".into()),
            ..good
        })
        .is_err());
    }
    #[tokio::test]
    async fn activity_only_tracks_authorized_requests_and_guard_drop_revocation() {
        let temp = tempfile::tempdir().unwrap();
        let peer = SecretKey::from_bytes(&[17; 32]).public();
        let stranger = SecretKey::from_bytes(&[18; 32]).public();
        let mut owner = OwnerDeviceState::open(temp.path().join("registry.json")).unwrap();
        let invite = owner.issue_invite().unwrap();
        let req = owner
            .pairing
            .request(&invite.code, peer, "Phone", Instant::now())
            .unwrap();
        owner
            .approve(&req.request_id, DevicePermissions::READ_ONLY)
            .unwrap();
        let grant = owner
            .registry
            .claim(&mut owner.pairing, &req.request_id, peer, Instant::now())
            .unwrap();
        let owner = Mutex::new(owner);
        assert!(
            check_file_auth(&owner, stranger, &grant.token, FileOperation::Download)
                .await
                .is_err()
        );
        assert!(owner
            .lock()
            .await
            .activity(stranger)
            .last_access_seconds_ago
            .is_none());
        assert!(owner
            .lock()
            .await
            .activity(peer)
            .last_access_seconds_ago
            .is_none());
        let list = match check_file_auth(&owner, peer, &grant.token, FileOperation::List).await {
            Ok(v) => v,
            Err(_) => panic!("authorized list rejected"),
        };
        assert!(owner
            .lock()
            .await
            .activity(peer)
            .last_access_seconds_ago
            .is_some());
        drop(list);
        let download =
            match check_file_auth(&owner, peer, &grant.token, FileOperation::Download).await {
                Ok(v) => v,
                Err(_) => panic!("authorized download rejected"),
            };
        assert_eq!(
            owner.lock().await.activity(peer).active_download_requests,
            1
        );
        drop(download);
        assert_eq!(
            owner.lock().await.activity(peer).active_download_requests,
            0
        );
        let cancelled =
            match check_file_auth(&owner, peer, &grant.token, FileOperation::Download).await {
                Ok(v) => v,
                Err(_) => panic!("authorized download rejected"),
            };
        assert!(owner.lock().await.revoke(peer).unwrap());
        drop(cancelled);
        assert!(owner
            .lock()
            .await
            .activity(peer)
            .last_access_seconds_ago
            .is_none());
        assert!(
            check_file_auth(&owner, peer, &grant.token, FileOperation::Download)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn old_guards_do_not_change_activity_after_revoke_and_repair_same_node() {
        fn enroll(owner: &mut OwnerDeviceState, peer: NodeId) -> String {
            let invite = owner.issue_invite().unwrap();
            let req = owner
                .pairing
                .request(&invite.code, peer, "Phone", Instant::now())
                .unwrap();
            owner
                .approve(&req.request_id, DevicePermissions::READ_ONLY)
                .unwrap();
            owner
                .registry
                .claim(&mut owner.pairing, &req.request_id, peer, Instant::now())
                .unwrap()
                .token
        }

        let temp = tempfile::tempdir().unwrap();
        let peer = SecretKey::from_bytes(&[19; 32]).public();
        let mut owner = OwnerDeviceState::open(temp.path().join("registry.json")).unwrap();
        let old_token = enroll(&mut owner, peer);
        let owner = Mutex::new(owner);
        let old_download = check_file_auth(&owner, peer, &old_token, FileOperation::Download)
            .await
            .ok()
            .expect("old download authorized");
        let old_list = check_file_auth(&owner, peer, &old_token, FileOperation::List)
            .await
            .ok()
            .expect("old list authorized");

        let new_token = {
            let mut state = owner.lock().await;
            assert!(state.revoke(peer).unwrap());
            assert!(state.activity(peer).last_access_seconds_ago.is_none());
            enroll(&mut state, peer)
        };
        assert!(
            check_file_auth(&owner, peer, &old_token, FileOperation::Download)
                .await
                .is_err()
        );
        let new_download = check_file_auth(&owner, peer, &new_token, FileOperation::Download)
            .await
            .ok()
            .expect("new download authorized");

        // A stale completion must change neither the count nor last access.
        let state = owner.lock().await;
        let unchanged = Instant::now() - Duration::from_secs(30);
        state
            .activities
            .lock()
            .unwrap()
            .get_mut(&peer)
            .unwrap()
            .last_access = unchanged;
        drop(old_download);
        drop(old_list);
        {
            let values = state.activities.lock().unwrap();
            let value = values.get(&peer).unwrap();
            assert_eq!(value.active_download_requests, 1);
            assert_eq!(value.last_access, unchanged);
        }
        drop(new_download);
        assert_eq!(state.activity(peer).active_download_requests, 0);
        assert!(
            state
                .activities
                .lock()
                .unwrap()
                .get(&peer)
                .unwrap()
                .last_access
                > unchanged
        );
    }

    async fn local_node(seed: u8) -> TrustedP2pNode {
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&[seed; 32]))
            .alpns(vec![TRUSTED_ALPN.to_vec()])
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .unwrap()
            .bind_addr("[::1]:0")
            .unwrap()
            .bind()
            .await
            .unwrap();
        TrustedP2pNode {
            endpoint,
            allowed_relay: None,
        }
    }

    async fn exchange_in_memory(
        request: Request,
        authenticated_peer: NodeId,
        sandbox: &RwLock<Option<SharedSandbox>>,
        owner: &Arc<Mutex<OwnerDeviceState>>,
    ) -> (Response, Vec<u8>) {
        let (mut client, server) = tokio::io::duplex(16 * 1024);
        let (mut recv, mut send) = tokio::io::split(server);
        write_frame(&mut client, &request, REQUEST_LIMIT)
            .await
            .unwrap();
        handle(&mut send, &mut recv, authenticated_peer, sandbox, owner)
            .await
            .unwrap();
        drop(send);
        drop(recv);
        let response = read_frame(&mut client, RESPONSE_LIMIT).await.unwrap();
        let mut body = Vec::new();
        client.read_to_end(&mut body).await.unwrap();
        (response, body)
    }

    #[tokio::test]
    async fn verifier_rejects_same_length_corruption_missing_digest_and_extra_bytes() {
        let payload = b"same length";
        let expected = crate::integrity::sha256_hex(&Sha256::digest(payload).into());
        let wrong = crate::integrity::sha256_hex(&Sha256::digest(b"bad file").into());
        for (data, trailer, extra, accepted) in [
            (payload.as_slice(), Some(expected.clone()), false, true),
            (
                b"same lengtX".as_slice(),
                Some(expected.clone()),
                false,
                false,
            ),
            (payload.as_slice(), Some(wrong), false, false),
            (payload.as_slice(), None, false, false),
            (payload.as_slice(), Some(expected), true, false),
        ] {
            let mut wire = data.to_vec();
            if let Some(sha256) = trailer {
                let frame = serde_json::to_vec(&Response::FileComplete { sha256 }).unwrap();
                wire.extend_from_slice(&(frame.len() as u32).to_be_bytes());
                wire.extend_from_slice(&frame);
            }
            if extra {
                wire.push(9);
            }
            let mut stream = wire.as_slice();
            let mut output = Vec::new();
            assert_eq!(
                receive_verified_file(&mut stream, &mut output, payload.len() as u64, || {})
                    .await
                    .is_ok(),
                accepted
            );
        }
        let empty = crate::integrity::sha256_hex(&Sha256::digest(b"").into());
        let frame = serde_json::to_vec(&Response::FileComplete { sha256: empty }).unwrap();
        let mut wire = (frame.len() as u32).to_be_bytes().to_vec();
        wire.extend_from_slice(&frame);
        let mut input = wire.as_slice();
        let mut output = Vec::new();
        assert!(receive_verified_file(&mut input, &mut output, 0, || {})
            .await
            .is_ok());
        assert!(output.is_empty());
    }

    #[tokio::test]
    async fn trusted_stream_dispatch_requires_pairing_and_persistent_authorization() {
        let dir = tempfile::tempdir().unwrap();
        let share = dir.path().join("share");
        std::fs::create_dir(&share).unwrap();
        std::fs::write(share.join("file.txt"), b"safe content").unwrap();
        std::fs::write(share.join(".env"), b"private dot file").unwrap();
        std::fs::create_dir(share.join(".git")).unwrap();
        std::fs::write(share.join(".git/config"), b"private nested config").unwrap();
        std::fs::write(share.join("editing.TMP"), b"temp").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path(), share.join("outside")).unwrap();
        let registry_path = dir.path().join("devices.json");
        let owner = Arc::new(Mutex::new(OwnerDeviceState::open(&registry_path).unwrap()));
        let sandbox = RwLock::new(Some(SharedSandbox::new(share).unwrap()));
        let phone = SecretKey::from_bytes(&[21; 32]).public();
        let stranger = SecretKey::from_bytes(&[22; 32]).public();
        assert!(matches!(
            exchange_in_memory(
                Request::List {
                    token: "bad".into()
                },
                phone,
                &sandbox,
                &owner
            )
            .await
            .0,
            Response::Error { .. }
        ));
        let invite = owner.lock().await.issue_invite().unwrap();
        let (Response::Waiting { request_id }, _) = exchange_in_memory(
            Request::Pair {
                invite: invite.code.clone(),
                label: "Phone".into(),
            },
            phone,
            &sandbox,
            &owner,
        )
        .await
        else {
            panic!("expected pending request")
        };
        assert!(matches!(
            exchange_in_memory(
                Request::Pair {
                    invite: invite.code,
                    label: "Replay".into()
                },
                stranger,
                &sandbox,
                &owner
            )
            .await
            .0,
            Response::Error { .. }
        ));
        assert!(matches!(
            exchange_in_memory(
                Request::Claim {
                    request_id: request_id.clone()
                },
                phone,
                &sandbox,
                &owner
            )
            .await
            .0,
            Response::ApprovalRequired
        ));
        owner
            .lock()
            .await
            .approve(&request_id, DevicePermissions::READ_ONLY)
            .unwrap();
        assert!(matches!(
            exchange_in_memory(
                Request::Claim {
                    request_id: request_id.clone()
                },
                stranger,
                &sandbox,
                &owner
            )
            .await
            .0,
            Response::Error { .. }
        ));
        let (Response::Granted { token, .. }, _) =
            exchange_in_memory(Request::Claim { request_id }, phone, &sandbox, &owner).await
        else {
            panic!("expected grant")
        };
        assert!(!std::fs::read_to_string(&registry_path)
            .unwrap()
            .contains(&token));
        assert!(matches!(
            exchange_in_memory(
                Request::List {
                    token: token.clone()
                },
                stranger,
                &sandbox,
                &owner
            )
            .await
            .0,
            Response::Error { .. }
        ));
        let (Response::Files { entries }, _) = exchange_in_memory(
            Request::List {
                token: token.clone(),
            },
            phone,
            &sandbox,
            &owner,
        )
        .await
        else {
            panic!("expected files")
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].relative_path, "file.txt");
        for name in [".env", ".git/config", "editing.TMP"] {
            assert!(matches!(
                exchange_in_memory(
                    Request::Download {
                        token: token.clone(),
                        relative_path: name.into()
                    },
                    phone,
                    &sandbox,
                    &owner
                )
                .await
                .0,
                Response::Error { .. }
            ));
            assert!(matches!(
                exchange_in_memory(
                    Request::ResumeDownload {
                        token: token.clone(),
                        relative_path: name.into(),
                        offset: 0,
                        version: None
                    },
                    phone,
                    &sandbox,
                    &owner
                )
                .await
                .0,
                Response::Error { .. }
            ));
        }

        let (Response::FileData { size_bytes }, body) = exchange_in_memory(
            Request::Download {
                token: token.clone(),
                relative_path: "file.txt".into(),
            },
            phone,
            &sandbox,
            &owner,
        )
        .await
        else {
            panic!("expected file")
        };
        assert_eq!(size_bytes, 12);
        assert_eq!(&body[..12], b"safe content");
        let mut trailer = &body[12..];
        let expected = crate::integrity::sha256_hex(&Sha256::digest(b"safe content").into());
        assert!(
            matches!(read_frame::<Response>(&mut trailer, RESPONSE_LIMIT).await.unwrap(),
            Response::FileComplete {sha256} if sha256 == expected)
        );
        assert!(trailer.is_empty());
        assert!(matches!(
            exchange_in_memory(
                Request::Download {
                    token: token.clone(),
                    relative_path: "../devices.json".into()
                },
                phone,
                &sandbox,
                &owner
            )
            .await
            .0,
            Response::Error { .. }
        ));
        owner.lock().await.revoke(phone).unwrap();
        assert!(matches!(
            exchange_in_memory(Request::List { token }, phone, &sandbox, &owner)
                .await
                .0,
            Response::Error { .. }
        ));
    }

    #[tokio::test]
    #[ignore = "actual interrupted native P2P cache lab"]
    async fn real_interrupted_native_resume_persists_partial_and_retries() {
        let pc = Arc::new(TrustedP2pNode::bind_from_bytes(&[203u8; 32]).await.unwrap());
        let port = pc
            .endpoint
            .bound_sockets()
            .iter()
            .find(|a| a.is_ipv4())
            .unwrap()
            .port();
        let addr = format!("127.0.0.1:{port}");
        let large = std::env::var("P2P_LARGE_LAB").ok().as_deref() == Some("1");
        let size: usize = if large { 128 * 1024 * 1024 } else { 256 * 1024 };
        let prefix: usize = if large { 32 * 1024 * 1024 } else { 65536 };
        let bytes: Vec<u8> = (0..size).map(|i| (i % 253) as u8).collect();
        let lab_start = Instant::now();
        let version = "d".repeat(64);
        let digest = crate::integrity::sha256_hex(&Sha256::digest(&bytes).into());
        let task = tokio::spawn({
            let pc = pc.clone();
            let bytes = bytes.clone();
            let version = version.clone();
            let digest = digest.clone();
            async move {
                let conn = pc.endpoint.accept().await.unwrap().await.unwrap();
                for attempt in 0..2 {
                    let (mut send, mut recv) = conn.accept_bi().await.unwrap();
                    let Request::ResumeDownload {
                        offset,
                        version: requested,
                        ..
                    } = read_frame(&mut recv, REQUEST_LIMIT).await.unwrap()
                    else {
                        panic!("unexpected request")
                    };
                    assert_eq!(offset, if attempt == 0 { 0 } else { prefix as u64 });
                    assert_eq!(
                        requested,
                        if attempt == 0 {
                            None
                        } else {
                            Some(version.clone())
                        }
                    );
                    write_frame(
                        &mut send,
                        &Response::ResumeFileData {
                            size_bytes: bytes.len() as u64,
                            offset,
                            version: version.clone(),
                        },
                        RESPONSE_LIMIT,
                    )
                    .await
                    .unwrap();
                    if attempt == 0 {
                        send.write_all(&bytes[..prefix]).await.unwrap();
                        send.finish().unwrap();
                    } else {
                        send.write_all(&bytes[offset as usize..]).await.unwrap();
                        write_frame(
                            &mut send,
                            &Response::FileComplete {
                                sha256: digest.clone(),
                            },
                            RESPONSE_LIMIT,
                        )
                        .await
                        .unwrap();
                        send.finish().unwrap();
                    }
                }
                let _ = conn.closed().await;
            }
        });
        let phone = TrustedP2pNode::bind_from_bytes(&[204u8; 32]).await.unwrap();
        let session = phone
            .connect_by_id(&pc.node_id().to_string(), &[addr])
            .await
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        let dest = root.path().join("destination");
        std::fs::write(&dest, b"previous verified").unwrap();
        assert!(session
            .download_resumable_with_receipt("fixture-token", "a", &dest, &cache)
            .await
            .is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous verified");
        let mut observed = Vec::new();
        let receipt = session
            .download_resumable_with_progress("fixture-token", "a", &dest, &cache, |p| {
                observed.push(p)
            })
            .await
            .unwrap();
        assert_eq!(observed.first().unwrap().written_bytes, prefix as u64);
        assert_eq!(observed.last().unwrap().phase, DownloadPhase::Published);
        assert!(observed
            .iter()
            .all(|p| p.written_bytes <= p.total_bytes && p.resumed_bytes == prefix as u64));
        assert!(observed
            .windows(2)
            .all(|w| w[0].written_bytes <= w[1].written_bytes));
        assert_eq!(observed.last().unwrap().written_bytes, bytes.len() as u64);
        assert_eq!(receipt.resumed_bytes, prefix as u64);
        assert_eq!(receipt.sha256, digest);
        assert_eq!(std::fs::read(dest).unwrap(), bytes);
        assert!(receipt.transport.observed_direct);
        if large {
            println!(
                "LARGE_P2P_METRICS {}",
                serde_json::json!({
                    "scope":"isolated localhost direct QUIC, actual interrupted body and native cache",
                    "file_bytes": size, "prefix_bytes": prefix, "suffix_bytes": size-prefix,
                    "sha256_matched":true,"elapsed_ms":lab_start.elapsed().as_millis()
                })
            );
        }
        phone.close().await;
        pc.close().await;
        task.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "isolated real QUIC cancellation and atomic publication lab"]
    async fn real_p2p_cancellation_cleans_only_owned_scope_and_preserves_publication() {
        use crate::resume_cache::{ResumeCache, ResumeManifest};
        use std::io::Write as _;
        let pc = Arc::new(TrustedP2pNode::bind_from_bytes(&[215u8; 32]).await.unwrap());
        let port = pc
            .endpoint
            .bound_sockets()
            .iter()
            .find(|a| a.is_ipv4())
            .unwrap()
            .port();
        let addr = format!("127.0.0.1:{port}");
        let id = pc.node_id().to_string();
        let bytes: Vec<u8> = (0..(256 * 1024)).map(|i| (i % 251) as u8).collect();
        let version = "a".repeat(64);
        let digest = crate::integrity::sha256_hex(&Sha256::digest(&bytes).into());
        let (header_started, header_ready) = tokio::sync::oneshot::channel();
        let peer = tokio::spawn({
            let pc = pc.clone();
            let bytes = bytes.clone();
            let version = version.clone();
            let digest = digest.clone();
            async move {
                let conn = pc.endpoint.accept().await.unwrap().await.unwrap();
                let mut header_started = Some(header_started);
                for attempt in 0..4 {
                    let (mut send, mut recv) = conn.accept_bi().await.unwrap();
                    let Request::ResumeDownload {
                        offset,
                        version: requested,
                        ..
                    } = read_frame(&mut recv, REQUEST_LIMIT).await.unwrap()
                    else {
                        panic!("unexpected request")
                    };
                    // Explicit cancellation must remove a partial. A retry
                    // over the same connection must restart at zero.
                    assert_eq!(offset, 0);
                    assert_eq!(requested, None);
                    if attempt == 0 {
                        header_started.take().unwrap().send(()).unwrap();
                    } else {
                        write_frame(
                            &mut send,
                            &Response::ResumeFileData {
                                size_bytes: bytes.len() as u64,
                                offset,
                                version: version.clone(),
                            },
                            RESPONSE_LIMIT,
                        )
                        .await
                        .unwrap();
                        if attempt == 1 {
                            send.write_all(&bytes[..64 * 1024]).await.unwrap();
                        } else {
                            send.write_all(&bytes).await.unwrap();
                        }
                    }
                    if attempt < 3 {
                        // Intentionally leave head/body/completion blocked.
                        // Cancellation must stop just this stream.
                        assert!(tokio::time::timeout(Duration::from_secs(5), send.stopped())
                            .await
                            .expect("receiver did not stop cancelled stream")
                            .unwrap()
                            .is_some());
                    } else {
                        write_frame(
                            &mut send,
                            &Response::FileComplete {
                                sha256: digest.clone(),
                            },
                            RESPONSE_LIMIT,
                        )
                        .await
                        .unwrap();
                        send.finish().unwrap();
                    }
                }
                let _ = conn.closed().await;
            }
        });
        let phone = TrustedP2pNode::bind_from_bytes(&[216u8; 32]).await.unwrap();
        let session = phone.connect_by_id(&id, &[addr]).await.unwrap();
        let root = tempfile::tempdir().unwrap();
        let cache_root = root.path().join("p2p-resume");
        let dest = root.path().join("already-verified.bin");
        std::fs::write(&dest, b"prior valid file").unwrap();
        // Another valid resumable scope is deliberately left in the same
        // cache root. A cancel must not sweep it.
        {
            let cache = ResumeCache::open(&cache_root, &id, "fixture-token", "other").unwrap();
            let mut file = cache
                .prepare(&ResumeManifest::new(version.clone(), 8).unwrap(), 0)
                .unwrap();
            file.write_all(b"keep").unwrap();
            file.sync_all().unwrap();
        }

        let control = DownloadCancellation::new();
        let request = control.clone();
        let cancel_header = tokio::spawn(async move {
            header_ready.await.unwrap();
            assert!(request.request_cancel());
        });
        let first = tokio::time::timeout(
            Duration::from_secs(3),
            session.download_resumable_cancellable_with_progress(
                "fixture-token",
                "a",
                &dest,
                &cache_root,
                &control,
                |_| panic!("no progress expected before response"),
            ),
        )
        .await
        .expect("cancelled header read did not wake")
        .unwrap_err();
        assert!(first.downcast_ref::<DownloadCancelled>().is_some());
        cancel_header.await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"prior valid file");
        // Immediate lock reacquisition confirms cleanup is complete.
        assert_eq!(
            ResumeCache::open(&cache_root, &id, "fixture-token", "a")
                .unwrap()
                .load()
                .unwrap()
                .0,
            0
        );

        for wanted in [DownloadPhase::Receiving, DownloadPhase::Verifying] {
            let control = DownloadCancellation::new();
            let request = control.clone();
            let (progress_ready, received) = tokio::sync::oneshot::channel();
            let mut progress_ready = Some(progress_ready);
            let cancel_read = tokio::spawn(async move {
                received.await.unwrap();
                // Receiver enters the next body/trailer read before the
                // cancellation request; the peer deliberately stalls there.
                tokio::time::sleep(Duration::from_millis(40)).await;
                assert!(request.request_cancel());
                assert!(request.request_cancel());
            });
            let mut observed = Vec::new();
            let err = tokio::time::timeout(
                Duration::from_secs(3),
                session.download_resumable_cancellable_with_progress(
                    "fixture-token",
                    "a",
                    &dest,
                    &cache_root,
                    &control,
                    |p| {
                        observed.push(p);
                        if p.written_bytes > 0 && p.phase == wanted {
                            if let Some(signal) = progress_ready.take() {
                                signal.send(()).unwrap();
                            }
                        }
                    },
                ),
            )
            .await
            .expect("cancelled body/completion read did not wake")
            .unwrap_err();
            cancel_read.await.unwrap();
            assert!(err.downcast_ref::<DownloadCancelled>().is_some());
            assert_eq!(observed.last().unwrap().phase, wanted);
            assert!(observed.iter().all(|p| p.phase != DownloadPhase::Published));
            assert_eq!(std::fs::read(&dest).unwrap(), b"prior valid file");
            assert_eq!(
                ResumeCache::open(&cache_root, &id, "fixture-token", "a")
                    .unwrap()
                    .load()
                    .unwrap()
                    .0,
                0
            );
        }
        assert_eq!(
            ResumeCache::open(&cache_root, &id, "fixture-token", "other")
                .unwrap()
                .load()
                .unwrap()
                .0,
            4
        );

        let control = DownloadCancellation::new();
        let receipt = session
            .download_resumable_cancellable_with_progress(
                "fixture-token",
                "a",
                &dest,
                &cache_root,
                &control,
                |p| {
                    if p.phase == DownloadPhase::Published {
                        // Once verified publication won, cancellation is too late.
                        assert!(!control.request_cancel());
                    }
                },
            )
            .await
            .unwrap();
        assert_eq!(receipt.resumed_bytes, 0);
        assert_eq!(receipt.size_bytes, bytes.len() as u64);
        assert_eq!(receipt.sha256, digest);
        assert_eq!(std::fs::read(&dest).unwrap(), bytes);
        assert!(!control.request_cancel());
        assert_eq!(
            ResumeCache::open(&cache_root, &id, "fixture-token", "other")
                .unwrap()
                .load()
                .unwrap()
                .0,
            4
        );
        phone.close().await;
        peer.await.unwrap();
        pc.close().await;
    }

    #[tokio::test]
    #[ignore = "actual QUIC resume wire protocol lab"]
    async fn real_p2p_resume_only_suffix_and_version_binding() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("share");
        std::fs::create_dir(&root).unwrap();
        let fixture: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
        std::fs::write(root.join("file.bin"), &fixture).unwrap();
        std::fs::write(root.join("empty.bin"), b"").unwrap();
        let sandbox = Arc::new(RwLock::new(Some(SharedSandbox::new(&root).unwrap())));
        let owner = Arc::new(Mutex::new(
            OwnerDeviceState::open(temp.path().join("registry.json")).unwrap(),
        ));
        let pc = Arc::new(TrustedP2pNode::bind_from_bytes(&[201u8; 32]).await.unwrap());
        let addr = format!(
            "127.0.0.1:{}",
            pc.endpoint
                .bound_sockets()
                .iter()
                .find(|a| a.is_ipv4())
                .unwrap()
                .port()
        );
        let task = tokio::spawn({
            let pc = pc.clone();
            let owner = owner.clone();
            async move { pc.serve(sandbox, owner).await }
        });
        let phone = TrustedP2pNode::bind_from_bytes(&[202u8; 32]).await.unwrap();
        let mut session = phone
            .connect_by_id(&pc.node_id().to_string(), std::slice::from_ref(&addr))
            .await
            .unwrap();
        let inv = owner.lock().await.issue_invite().unwrap();
        let req = session.request_pair(&inv.code, "phone").await.unwrap();
        owner
            .lock()
            .await
            .approve(&req, DevicePermissions::READ_ONLY)
            .unwrap();
        let ClaimResult::Granted { token, .. } = session.claim(&req).await.unwrap() else {
            panic!("pairing failed")
        };
        async fn request_resume(
            session: &TrustedSession,
            token: &str,
            path: &str,
            offset: u64,
            version: Option<String>,
        ) -> (Response, iroh::endpoint::RecvStream) {
            let (mut send, mut recv) = session.conn.open_bi().await.unwrap();
            write_frame(
                &mut send,
                &Request::ResumeDownload {
                    token: token.into(),
                    relative_path: path.into(),
                    offset,
                    version,
                },
                REQUEST_LIMIT,
            )
            .await
            .unwrap();
            send.finish().unwrap();
            let response = read_frame(&mut recv, RESPONSE_LIMIT).await.unwrap();
            (response, recv)
        }
        let (
            Response::ResumeFileData {
                size_bytes,
                offset,
                version,
            },
            mut recv,
        ) = request_resume(&session, &token, "file.bin", 0, None).await
        else {
            panic!("initial resume header missing")
        };
        assert_eq!(size_bytes, fixture.len() as u64);
        assert_eq!(offset, 0);
        let mut prefix = vec![0u8; 65536];
        recv.read_exact(&mut prefix).await.unwrap();
        assert_eq!(prefix, fixture[..65536]);
        drop(recv);
        session.conn.close(0u32.into(), b"interrupted");
        phone.network_changed().await;
        session = phone
            .connect_by_id(&pc.node_id().to_string(), std::slice::from_ref(&addr))
            .await
            .unwrap();
        let (
            Response::ResumeFileData {
                size_bytes,
                offset,
                version: current,
            },
            mut recv,
        ) = request_resume(
            &session,
            &token,
            "file.bin",
            prefix.len() as u64,
            Some(version.clone()),
        )
        .await
        else {
            panic!("resume header missing")
        };
        assert_eq!(offset, 65536);
        assert_eq!(current, version);
        let mut suffix = vec![0u8; (size_bytes - offset) as usize];
        recv.read_exact(&mut suffix).await.unwrap();
        assert_eq!(suffix, fixture[65536..]);
        prefix.extend_from_slice(&suffix);
        let Response::FileComplete { sha256 } =
            read_frame(&mut recv, RESPONSE_LIMIT).await.unwrap()
        else {
            panic!("digest missing")
        };
        assert_eq!(
            sha256,
            crate::integrity::sha256_hex(&Sha256::digest(&prefix).into())
        );
        assert_eq!(prefix, fixture);
        let (Response::ResumeFileData { offset, .. }, mut recv) = request_resume(
            &session,
            &token,
            "file.bin",
            size_bytes,
            Some(version.clone()),
        )
        .await
        else {
            panic!("digest-only resume missing")
        };
        assert_eq!(offset, size_bytes);
        assert!(matches!(
            read_frame::<Response>(&mut recv, RESPONSE_LIMIT)
                .await
                .unwrap(),
            Response::FileComplete { .. }
        ));
        assert!(matches!(
            request_resume(
                &session,
                &token,
                "file.bin",
                size_bytes + 1,
                Some(version.clone())
            )
            .await
            .0,
            Response::ResumeRejected
        ));
        let (Response::ResumeFileData { size_bytes: 0, .. }, mut recv) =
            request_resume(&session, &token, "empty.bin", 0, None).await
        else {
            panic!("empty file header missing")
        };
        assert!(matches!(
            read_frame::<Response>(&mut recv, RESPONSE_LIMIT)
                .await
                .unwrap(),
            Response::FileComplete { .. }
        ));
        use crate::resume_cache::{ResumeCache, ResumeManifest};
        use std::io::Write as _;
        let cache_root = temp.path().join("native-cache");
        let seed = |corrupt: bool| {
            let cache =
                ResumeCache::open(&cache_root, &pc.node_id().to_string(), &token, "file.bin")
                    .unwrap();
            let manifest = ResumeManifest::new(version.clone(), size_bytes).unwrap();
            let mut file = cache.prepare(&manifest, 0).unwrap();
            if corrupt {
                file.write_all(&vec![255u8; 65536]).unwrap();
            } else {
                file.write_all(&fixture[..65536]).unwrap();
            }
            file.sync_all().unwrap();
        };
        seed(false);
        let dest = temp.path().join("native-resume.bin");
        let receipt = session
            .download_resumable_with_receipt(&token, "file.bin", &dest, &cache_root)
            .await
            .unwrap();
        assert_eq!(receipt.resumed_bytes, 65536);
        assert_eq!(std::fs::read(&dest).unwrap(), fixture);
        seed(true);
        let receipt = session
            .download_resumable_with_receipt(&token, "file.bin", &dest, &cache_root)
            .await
            .unwrap();
        assert_eq!(receipt.resumed_bytes, 0);
        assert_eq!(std::fs::read(&dest).unwrap(), fixture);
        seed(false);
        let stage = tempfile::NamedTempFile::new_in(&root).unwrap();
        std::fs::write(stage.path(), vec![2u8; fixture.len()]).unwrap();
        stage.persist(root.join("file.bin")).unwrap();
        let receipt = session
            .download_resumable_with_receipt(&token, "file.bin", &dest, &cache_root)
            .await
            .unwrap();
        assert_eq!(receipt.resumed_bytes, 0);
        assert_eq!(std::fs::read(&dest).unwrap(), vec![2u8; fixture.len()]);
        assert!(matches!(
            request_resume(&session, &token, "file.bin", 65536, Some(version))
                .await
                .0,
            Response::ResumeRejected
        ));
        assert!(owner.lock().await.revoke(phone.node_id()).unwrap());
        assert!(timeout(Duration::from_secs(2), session.conn.closed())
            .await
            .is_ok());
        let fresh = phone
            .connect_by_id(&pc.node_id().to_string(), std::slice::from_ref(&addr))
            .await
            .unwrap();
        assert!(matches!(
            request_resume(&fresh, &token, "file.bin", 0, None).await.0,
            Response::Error { .. }
        ));
        phone.close().await;
        pc.close().await;
        task.abort();
    }

    #[tokio::test]
    async fn large_listing_pages_are_bounded_and_truncation_is_rejected() {
        let entries: Vec<_> = (0..6500)
            .map(|i| FileEntry {
                relative_path: format!("folder/{i:04}-{}.txt", "a".repeat(130)),
                size_bytes: 7,
                modified_at: chrono::Utc::now(),
                is_dir: false,
            })
            .collect();
        let pages = list_pages(entries).unwrap();
        assert!(pages.len() > 1);
        assert!(pages
            .iter()
            .all(|page| serde_json::to_vec(page).unwrap().len() <= RESPONSE_LIMIT));
        let (mut client, mut server) = tokio::io::duplex(64 * 1024);
        let writer = tokio::spawn(async move {
            for page in pages {
                write_frame(&mut server, &page, RESPONSE_LIMIT)
                    .await
                    .unwrap();
            }
            server.shutdown().await.unwrap();
        });
        let listed = receive_list(&mut client).await.unwrap();
        writer.await.unwrap();
        assert_eq!(listed.len(), 6500);
        assert!(listed.first().unwrap().relative_path.contains("0000-"));
        assert!(listed.last().unwrap().relative_path.contains("6499-"));
        let (mut client, mut server) = tokio::io::duplex(1024);
        write_frame(
            &mut server,
            &Response::FilesPage {
                entries: vec![listed[0].clone()],
            },
            RESPONSE_LIMIT,
        )
        .await
        .unwrap();
        server.shutdown().await.unwrap();
        assert!(receive_list(&mut client).await.is_err());
    }

    #[tokio::test]
    #[ignore = "actual QUIC large-directory listing lab"]
    async fn real_large_directory_listing_multiple_frames() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("share");
        std::fs::create_dir(&root).unwrap();
        for i in 0..6500 {
            std::fs::write(
                root.join(format!("{i:04}-{}.txt", "a".repeat(130))),
                b"fixture",
            )
            .unwrap();
        }
        let sandbox = Arc::new(RwLock::new(Some(SharedSandbox::new(root).unwrap())));
        let owner = Arc::new(Mutex::new(
            OwnerDeviceState::open(temp.path().join("registry.json")).unwrap(),
        ));
        let pc = Arc::new(TrustedP2pNode::bind_from_bytes(&[193u8; 32]).await.unwrap());
        let port = pc
            .endpoint
            .bound_sockets()
            .iter()
            .find(|a| a.is_ipv4())
            .unwrap()
            .port();
        let task = tokio::spawn({
            let pc = pc.clone();
            let owner = owner.clone();
            async move { pc.serve(sandbox, owner).await }
        });
        let phone = TrustedP2pNode::bind_from_bytes(&[194u8; 32]).await.unwrap();
        let session = phone
            .connect_by_id(&pc.node_id().to_string(), &[format!("127.0.0.1:{port}")])
            .await
            .unwrap();
        let inv = owner.lock().await.issue_invite().unwrap();
        let request = session.request_pair(&inv.code, "phone").await.unwrap();
        owner
            .lock()
            .await
            .approve(&request, DevicePermissions::READ_ONLY)
            .unwrap();
        let ClaimResult::Granted { token, .. } = session.claim(&request).await.unwrap() else {
            panic!("pairing failed")
        };
        let entries = session.list(&token).await.unwrap();
        assert_eq!(entries.len(), 6500);
        assert!(entries.iter().all(|entry| entry.size_bytes == 7));
        assert!(entries[0].relative_path.starts_with("0000-"));
        assert!(entries[6499].relative_path.starts_with("6499-"));
        assert!(owner.lock().await.revoke(phone.node_id()).unwrap());
        assert!(session.list(&token).await.is_err());
        pc.close().await;
        phone.close().await;
        task.abort();
    }

    #[tokio::test]
    #[ignore = "actual UDP desktop restart and port collision lab"]
    async fn real_desktop_stable_lan_port_and_collision_fallback() {
        // Endpoint shutdown can finish before the OS releases its UDP socket.
        // Wait for actual exclusive binding, never skip a collision assertion.
        async fn occupy_after_close(port: u16) -> std::net::UdpSocket {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                match std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, port)) {
                    Ok(socket) => return socket,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::AddrInUse
                            && tokio::time::Instant::now() < deadline =>
                    {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    Err(e) => panic!("desktop UDP port was not released: {e}"),
                }
            }
        }
        let bytes = [191u8; 32];
        let id = SecretKey::from_bytes(&bytes).public();
        let preferred = stable_desktop_port(id);
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("share");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("hello.txt"), b"LAN restart").unwrap();
        let registry = temp.path().join("registry.json");
        let sb = Arc::new(RwLock::new(Some(SharedSandbox::new(root).unwrap())));
        let pc = Arc::new(
            TrustedP2pNode::bind_desktop_from_bytes(&bytes, None)
                .await
                .unwrap(),
        );
        assert!(pc
            .endpoint
            .bound_sockets()
            .iter()
            .any(|a| a.is_ipv4() && a.port() == preferred));
        let owner = Arc::new(Mutex::new(OwnerDeviceState::open(&registry).unwrap()));
        let task = tokio::spawn({
            let pc = pc.clone();
            let sb = sb.clone();
            let owner = owner.clone();
            async move { pc.serve(sb, owner).await }
        });
        let phone = TrustedP2pNode::bind_from_bytes(&[192u8; 32]).await.unwrap();
        let qr = vec![format!("127.0.0.1:{preferred}")];
        let session = phone.connect_by_id(&id.to_string(), &qr).await.unwrap();
        let invite = owner.lock().await.issue_invite().unwrap();
        let req = session.request_pair(&invite.code, "phone").await.unwrap();
        owner
            .lock()
            .await
            .approve(&req, DevicePermissions::READ_ONLY)
            .unwrap();
        let ClaimResult::Granted { token, .. } = session.claim(&req).await.unwrap() else {
            panic!("pairing failed")
        };
        assert_eq!(session.list(&token).await.unwrap().len(), 1);
        pc.close().await;
        task.abort();
        let _ = task.await;
        drop(pc);
        drop(occupy_after_close(preferred).await);
        let restarted = Arc::new(
            TrustedP2pNode::bind_desktop_from_bytes(&bytes, None)
                .await
                .unwrap(),
        );
        assert_eq!(restarted.node_id(), id);
        assert!(restarted
            .endpoint
            .bound_sockets()
            .iter()
            .any(|a| a.is_ipv4() && a.port() == preferred));
        let owner = Arc::new(Mutex::new(OwnerDeviceState::open(&registry).unwrap()));
        let task = tokio::spawn({
            let pc = restarted.clone();
            async move { pc.serve(sb, owner).await }
        });
        phone.network_changed().await;
        // Same QR and token, no archive, relay or new scan.
        assert_eq!(
            phone
                .connect_by_id(&id.to_string(), &qr)
                .await
                .unwrap()
                .list(&token)
                .await
                .unwrap()
                .len(),
            1
        );
        let old_qr = vec![format!(
            "127.0.0.1:{}",
            if preferred == 40000 { 40001 } else { 40000 }
        )];
        assert_eq!(
            phone
                .connect_by_id(&id.to_string(), &old_qr)
                .await
                .unwrap()
                .list(&token)
                .await
                .unwrap()
                .len(),
            1
        );
        restarted.close().await;
        task.abort();
        let _ = task.await;
        drop(restarted);
        let _occupied = occupy_after_close(preferred).await;
        let fallback = TrustedP2pNode::bind_desktop_from_bytes(&bytes, None)
            .await
            .unwrap();
        assert_eq!(fallback.node_id(), id);
        assert!(!fallback
            .endpoint
            .bound_sockets()
            .iter()
            .any(|a| a.is_ipv4() && a.port() == preferred));
        fallback.close().await;
        phone.close().await;
    }

    #[tokio::test]
    async fn owner_revocation_clears_pending_and_notifies_connection_watchers() {
        let root = tempfile::tempdir().unwrap();
        let mut state = OwnerDeviceState::open(root.path().join("registry.json")).unwrap();
        let peer = SecretKey::from_bytes(&[207u8; 32]).public();
        let inv = state.issue_invite().unwrap();
        let pending = state
            .pairing
            .request(&inv.code, peer, "pending", Instant::now())
            .unwrap();
        assert_eq!(state.pending().unwrap().request_id, pending.request_id);
        let mut signal = state.revocations.subscribe();
        assert!(state.revoke(peer).unwrap());
        assert!(state.pending().is_none());
        assert_eq!(signal.recv().await.unwrap(), peer);
        assert!(!state.revoke(peer).unwrap());
    }

    #[tokio::test]
    async fn global_pairing_failure_budget_does_not_block_valid_invitation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("share");
        std::fs::create_dir(&root).unwrap();
        let owner = Arc::new(Mutex::new(
            OwnerDeviceState::open(temp.path().join("registry.json")).unwrap(),
        ));
        let sandbox = RwLock::new(Some(SharedSandbox::new(root).unwrap()));
        let invite = owner.lock().await.issue_invite().unwrap();
        for i in 0..160u32 {
            let mut key = [0u8; 32];
            key[..4].copy_from_slice(&i.to_le_bytes());
            let peer = SecretKey::from_bytes(&key).public();
            assert!(matches!(
                exchange_in_memory(
                    Request::Pair {
                        invite: "wrong".into(),
                        label: "untrusted".into(),
                    },
                    peer,
                    &sandbox,
                    &owner
                )
                .await
                .0,
                Response::Error { .. }
            ));
        }
        let good = SecretKey::from_bytes(&[172; 32]).public();
        let (Response::Waiting { request_id }, _) = exchange_in_memory(
            Request::Pair {
                invite: invite.code,
                label: "authorized".into(),
            },
            good,
            &sandbox,
            &owner,
        )
        .await
        else {
            panic!("valid fresh invite blocked by global budget")
        };
        owner
            .lock()
            .await
            .approve(&request_id, DevicePermissions::READ_ONLY)
            .unwrap();
        assert!(matches!(
            exchange_in_memory(Request::Claim { request_id }, good, &sandbox, &owner)
                .await
                .0,
            Response::Granted { .. }
        ));
    }

    #[tokio::test]
    async fn repeated_wrong_pair_requests_and_file_guesses_are_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("share");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("x.txt"), b"fixture").unwrap();
        let owner = Arc::new(Mutex::new(
            OwnerDeviceState::open(temp.path().join("registry.json")).unwrap(),
        ));
        let sandbox = RwLock::new(Some(SharedSandbox::new(root).unwrap()));
        let bad = SecretKey::from_bytes(&[31; 32]).public();
        let good = SecretKey::from_bytes(&[32; 32]).public();
        let invite = owner.lock().await.issue_invite().unwrap();
        let (Response::Waiting { request_id }, _) = exchange_in_memory(
            Request::Pair {
                invite: invite.code,
                label: "Good".into(),
            },
            good,
            &sandbox,
            &owner,
        )
        .await
        else {
            panic!("valid pairing failed")
        };
        owner
            .lock()
            .await
            .approve(&request_id, DevicePermissions::READ_ONLY)
            .unwrap();
        for _ in 0..8 {
            assert!(matches!(
                exchange_in_memory(
                    Request::Pair {
                        invite: "wrong".into(),
                        label: "Bad".into()
                    },
                    bad,
                    &sandbox,
                    &owner
                )
                .await
                .0,
                Response::Error { .. }
            ));
        }
        let (Response::Error { message }, _) = exchange_in_memory(
            Request::Pair {
                invite: "wrong".into(),
                label: "Bad".into(),
            },
            bad,
            &sandbox,
            &owner,
        )
        .await
        else {
            panic!("expected blocked")
        };
        assert!(message.contains("too many"));
        let (Response::Granted { token, .. }, _) =
            exchange_in_memory(Request::Claim { request_id }, good, &sandbox, &owner).await
        else {
            panic!("rightful pending device was blocked")
        };
        for _ in 0..8 {
            assert!(matches!(
                exchange_in_memory(
                    Request::List {
                        token: "wrong".into()
                    },
                    bad,
                    &sandbox,
                    &owner
                )
                .await
                .0,
                Response::Error { .. }
            ));
        }
        let (Response::Error { message }, _) = exchange_in_memory(
            Request::List {
                token: "wrong".into(),
            },
            bad,
            &sandbox,
            &owner,
        )
        .await
        else {
            panic!("expected rate limited")
        };
        assert!(message.contains("too many"));
        assert!(matches!(
            exchange_in_memory(Request::List { token }, good, &sandbox, &owner)
                .await
                .0,
            Response::Files { .. }
        ));
        let slots: PeerSlots = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let mut held = (0..4)
            .map(|_| PeerSlot::acquire(&slots, bad).unwrap())
            .collect::<Vec<_>>();
        assert!(PeerSlot::acquire(&slots, bad).is_none());
        assert!(PeerSlot::acquire(&slots, good).is_some());
        held.pop();
        assert!(PeerSlot::acquire(&slots, bad).is_some());
        drop(held);
        assert!(slots.lock().unwrap().is_empty());
    }

    enum LabRoute {
        Direct(Vec<String>),
        PrivateRelay(PeerReachability),
    }

    /// Baseline only: independent QUIC handshakes in a single isolated
    /// environment. Real cross-NAT statistics require separate networks.
    async fn sample_local_transfers(
        phone: &TrustedP2pNode,
        pc_id: NodeId,
        token: &str,
        route: LabRoute,
        share: &Path,
        output_directory: &Path,
    ) {
        use sha2::{Digest, Sha256};
        let fixture: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
        std::fs::write(share.join("benchmark.bin"), &fixture).unwrap();
        let expected = Sha256::digest(&fixture);
        let output = output_directory.join("bench-received.bin");
        let mut connect_ms = Vec::new();
        let mut transfer_ms = Vec::new();
        let mut rtts = Vec::new();
        for _ in 0..10 {
            let started = Instant::now();
            let session = match &route {
                LabRoute::Direct(addresses) => {
                    phone.connect_by_id(&pc_id.to_string(), addresses).await
                }
                LabRoute::PrivateRelay(hints) => {
                    phone
                        .connect_by_reachability(&pc_id.to_string(), hints)
                        .await
                }
            }
            .expect("benchmark connection");
            connect_ms.push(started.elapsed().as_secs_f64() * 1000.0);
            let started = Instant::now();
            let receipt = session
                .download_with_receipt(token, "benchmark.bin", &output)
                .await
                .unwrap();
            transfer_ms.push(started.elapsed().as_secs_f64() * 1000.0);
            if let Some(rtt) = receipt.transport.last_rtt_ms {
                rtts.push(rtt as f64);
            }
            assert_eq!(receipt.size_bytes, fixture.len() as u64);
            assert_eq!(Sha256::digest(std::fs::read(&output).unwrap()), expected);
            match &route {
                LabRoute::Direct(_) => {
                    assert!(receipt.transport.observed_direct);
                    assert!(!receipt.transport.observed_relay);
                }
                LabRoute::PrivateRelay(_) => {
                    assert!(receipt.transport.observed_relay);
                    assert!(!receipt.transport.observed_direct);
                }
            }
            std::fs::remove_file(&output).unwrap();
            session
                .conn
                .close(0u32.into(), b"benchmark sample complete");
            // Give the server's connection slot guard a chance to release.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        std::fs::remove_file(share.join("benchmark.bin")).unwrap();
        fn percentile(values: &[f64], p: f64) -> f64 {
            if values.is_empty() {
                return 0.0;
            }
            let mut sorted = values.to_vec();
            sorted.sort_by(|a, b| a.total_cmp(b));
            sorted[((sorted.len() as f64 * p).ceil() as usize).saturating_sub(1)]
        }
        let label = match route {
            LabRoute::Direct(_) => "local-direct",
            LabRoute::PrivateRelay(_) => "local-private-relay",
        };
        println!(
            "LAB_METRICS {}",
            serde_json::json!({
                "scope":"isolated local transport, not cross-NAT",
                "route":label,"attempts":10,"successful":10,"bytes_each":fixture.len(),
                "connect_ms_p50":percentile(&connect_ms,0.5),"connect_ms_p95":percentile(&connect_ms,0.95),
                "transfer_ms_p50":percentile(&transfer_ms,0.5),"transfer_ms_p95":percentile(&transfer_ms,0.95),
                "rtt_ms_p50":percentile(&rtts,0.5),
                "sha256_matches":10,
            })
        );
    }

    /// Real local HTTPS relay. No public services, no direct UDP transports,
    /// no disabled certificate validation, no user files. The relay itself
    /// enforces an identity allowlist, independently from application grants.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "isolated real HTTPS relay integration lab"]
    async fn real_self_hosted_relay_only_transfer_and_allowlist() {
        use iroh::tls::CaTlsConfig;
        use iroh_relay::server::{
            testing::self_signed_tls_certs_and_config, Access, AccessControl, CertConfig,
            ClientRequest, RelayConfig as ServerRelayConfig, RelayUrls, Server, ServerConfig,
            TlsConfig,
        };
        use std::net::Ipv4Addr;

        #[derive(Debug)]
        struct AllowList(Vec<NodeId>);
        impl AccessControl for AllowList {
            async fn on_connect(&self, request: &ClientRequest) -> Access {
                if self.0.contains(&request.endpoint_id()) {
                    Access::Allow
                } else {
                    Access::Deny {
                        reason: Some("not on test relay allowlist".into()),
                    }
                }
            }
        }

        let (certificates, tls_server) = self_signed_tls_certs_and_config();
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap()
            .into_std()
            .unwrap();
        let relay_addr = listener.local_addr().unwrap();
        let relay_url: RelayUrl = format!("https://{}", relay_addr).parse().unwrap();
        let pc_id = SecretKey::from_bytes(&[41; 32]).public();
        let phone_id = SecretKey::from_bytes(&[42; 32]).public();
        let outsider_id = SecretKey::from_bytes(&[43; 32]).public();
        let make_server = |listener| {
            let tls_server = tls_server.clone();
            let relay_url = relay_url.clone();
            async move {
                let tls = TlsConfig::from_https_listener(
                    listener,
                    CertConfig::Manual {
                        server_config: tls_server,
                    },
                )
                .unwrap();
                let mut relay_cfg = ServerRelayConfig::new((Ipv4Addr::LOCALHOST, 0));
                relay_cfg.tls = Some(tls);
                relay_cfg.key_cache_capacity = Some(1024);
                relay_cfg.access = Arc::new(AllowList(vec![pc_id, phone_id, outsider_id]));
                relay_cfg.relay_urls = Some(RelayUrls::new([relay_url]).unwrap());
                relay_cfg.min_protocol_version = iroh::RelayProtocolVersion::V3;
                let mut server_cfg = ServerConfig::default();
                server_cfg.relay = Some(relay_cfg);
                Server::spawn(server_cfg).await.unwrap()
            }
        };
        let server = make_server(listener).await;
        let map: RelayMap = iroh::RelayConfig::new(relay_url.clone(), None).into();
        let roots = CaTlsConfig::custom_roots(certificates);
        let make_node = |seed| {
            let map = map.clone();
            let relay = relay_url.clone();
            let roots = roots.clone();
            async move {
                let endpoint = Endpoint::builder(presets::Minimal)
                    .secret_key(SecretKey::from_bytes(&[seed; 32]))
                    .alpns(vec![TRUSTED_ALPN.to_vec()])
                    .relay_mode(RelayMode::Custom(map))
                    .ca_tls_config(roots)
                    .clear_ip_transports()
                    .bind()
                    .await
                    .unwrap();
                TrustedP2pNode {
                    endpoint,
                    allowed_relay: Some(relay),
                }
            }
        };
        let pc = Arc::new(make_node(41).await);
        let phone = make_node(42).await;
        let outsider = make_node(43).await;
        let blocked = make_node(44).await;
        timeout(Duration::from_secs(15), async {
            tokio::join!(
                pc.endpoint.online(),
                phone.endpoint.online(),
                outsider.endpoint.online()
            );
        })
        .await
        .expect("allowlisted endpoints should reach local TLS relay");
        timeout(Duration::from_secs(15), async {
            loop {
                let statuses = blocked.endpoint.home_relay_status().get();
                if statuses
                    .iter()
                    .any(|status| status.auth_denied_reason().is_some())
                {
                    assert!(!statuses.iter().any(|status| status.is_connected()));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("unlisted endpoint rejected by relay itself");

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("share");
        std::fs::create_dir(&root).unwrap();
        let large = std::env::var("P2P_LARGE_LAB").ok().as_deref() == Some("1");
        let fixture = vec![0x63_u8; if large { 128 * 1024 * 1024 } else { 128 * 1024 }];
        let relay_prefix: usize = if large { 32 * 1024 * 1024 } else { 32768 };
        std::fs::write(root.join("fixture.bin"), &fixture).unwrap();
        let owner = Arc::new(Mutex::new(
            OwnerDeviceState::open(temp.path().join("registry.json")).unwrap(),
        ));
        let sandbox = Arc::new(RwLock::new(Some(SharedSandbox::new(&root).unwrap())));
        let serve = tokio::spawn({
            let pc = pc.clone();
            let owner = owner.clone();
            async move { pc.serve(sandbox, owner).await }
        });
        let hints = pc.reachability();
        assert_eq!(hints.relay_url, Some(relay_url.to_string()));
        assert!(
            hints.direct_addrs.is_empty(),
            "fixture must not permit a direct IP path"
        );
        let session = phone
            .connect_by_reachability(&pc_id.to_string(), &hints)
            .await
            .unwrap();
        let stranger = outsider
            .connect_by_reachability(&pc_id.to_string(), &hints)
            .await
            .unwrap();
        assert!(stranger.list("invalid").await.is_err());
        let invite = owner.lock().await.issue_invite().unwrap();
        let request = session.request_pair(&invite.code, "phone").await.unwrap();
        owner
            .lock()
            .await
            .approve(&request, DevicePermissions::READ_ONLY)
            .unwrap();
        assert!(stranger.claim(&request).await.is_err());
        let ClaimResult::Granted { token, .. } = session.claim(&request).await.unwrap() else {
            panic!("approved device did not obtain grant")
        };
        assert!(stranger.list(&token).await.is_err());
        assert_eq!(
            session.list(&token).await.unwrap()[0].relative_path,
            "fixture.bin"
        );
        let destination = temp.path().join("download.bin");
        let receipt = session
            .download_with_receipt(&token, "fixture.bin", &destination)
            .await
            .unwrap();
        assert_eq!(receipt.size_bytes, fixture.len() as u64);
        assert_eq!(
            receipt.sha256,
            crate::integrity::sha256_hex(&Sha256::digest(&fixture).into())
        );
        assert!(receipt.transport.observed_relay);
        assert!(!receipt.transport.observed_direct);
        assert_eq!(receipt.transport.last, SelectedPath::PrivateRelay);

        assert_eq!(std::fs::read(destination).unwrap(), fixture);
        assert!(session
            .conn
            .paths()
            .iter()
            .any(|path| path.is_selected() && path.is_relay()));
        assert!(!session.conn.paths().iter().any(|path| path.is_ip()));
        sample_local_transfers(
            &phone,
            pc_id,
            &token,
            LabRoute::PrivateRelay(hints.clone()),
            &root,
            temp.path(),
        )
        .await;
        // Persist an actual prefix delivered over the forced private relay.
        // The native client must resume it after the relay restarts.
        let cache_root = temp.path().join("relay-resume-cache");
        {
            use crate::resume_cache::{ResumeCache, ResumeManifest};
            use std::io::Write as _;
            let (mut send, mut recv) = session.conn.open_bi().await.unwrap();
            write_frame(
                &mut send,
                &Request::ResumeDownload {
                    token: token.clone(),
                    relative_path: "fixture.bin".into(),
                    offset: 0,
                    version: None,
                },
                REQUEST_LIMIT,
            )
            .await
            .unwrap();
            send.finish().unwrap();
            let Response::ResumeFileData {
                size_bytes,
                version,
                ..
            } = read_frame(&mut recv, RESPONSE_LIMIT).await.unwrap()
            else {
                panic!("relay resume header missing")
            };
            let mut prefix = vec![0u8; relay_prefix];
            recv.read_exact(&mut prefix).await.unwrap();
            assert_eq!(prefix, fixture[..relay_prefix]);
            drop(recv);
            let cache =
                ResumeCache::open(&cache_root, &pc_id.to_string(), &token, "fixture.bin").unwrap();
            let mut partial = cache
                .prepare(&ResumeManifest::new(version, size_bytes).unwrap(), 0)
                .unwrap();
            partial.write_all(&prefix).unwrap();
            partial.sync_all().unwrap();
        }
        // Stop the actual relay while both endpoints and their keys stay alive.
        // There must be no hidden public fallback or false successful response.
        let large_resume_start = Instant::now();
        server.shutdown().await.unwrap();
        timeout(Duration::from_secs(12), async {
            loop {
                if !pc
                    .endpoint
                    .home_relay_status()
                    .get()
                    .iter()
                    .any(|r| r.is_connected())
                    && !phone
                        .endpoint
                        .home_relay_status()
                        .get()
                        .iter()
                        .any(|r| r.is_connected())
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("endpoints must observe the relay outage");
        let during_outage = timeout(Duration::from_secs(4), session.list(&token)).await;
        assert!(
            !matches!(during_outage, Ok(Ok(_))),
            "relay-only outage must not report success"
        );
        let replacement_listener = tokio::net::TcpListener::bind(relay_addr)
            .await
            .unwrap()
            .into_std()
            .unwrap();
        let server = make_server(replacement_listener).await;
        pc.network_changed().await;
        phone.network_changed().await;
        timeout(Duration::from_secs(20), async {
            tokio::join!(pc.endpoint.online(), phone.endpoint.online());
        })
        .await
        .expect("private endpoints must reconnect to the same configured relay");
        let reconnected = phone
            .connect_by_reachability(&pc_id.to_string(), &pc.reachability())
            .await
            .unwrap();
        let second = temp.path().join("after-restart.bin");
        let resumed = reconnected
            .download_resumable_with_receipt(&token, "fixture.bin", &second, &cache_root)
            .await
            .unwrap();
        assert_eq!(resumed.size_bytes, fixture.len() as u64);
        assert_eq!(resumed.resumed_bytes, relay_prefix as u64);
        assert!(resumed.transport.observed_relay);
        assert_eq!(std::fs::read(second).unwrap(), fixture);
        if large {
            println!(
                "LARGE_P2P_METRICS {}",
                serde_json::json!({
                    "scope":"isolated forced private HTTPS relay, relay restart and native cache",
                    "file_bytes":fixture.len(),"prefix_bytes":relay_prefix,
                    "suffix_bytes":fixture.len()-relay_prefix,"sha256_matched":true,
                    "restart_resume_elapsed_ms":large_resume_start.elapsed().as_millis()
                })
            );
        }
        assert!(owner.lock().await.revoke(phone_id).unwrap());
        assert!(reconnected.list(&token).await.is_err());
        println!("PASS private relay outage, explicit network refresh and reconnect retain trusted identity");
        // A peer-supplied relay different from local configuration is never dialed.
        let forged = PeerReachability {
            relay_url: Some("https://other.example.test/".into()),
            ..hints
        };
        assert!(phone
            .connect_by_reachability(&pc_id.to_string(), &forged)
            .await
            .is_err());
        pc.close().await;
        phone.close().await;
        outsider.close().await;
        blocked.close().await;
        serve.abort();
        server.shutdown().await.unwrap();
        println!("PASS actual private TLS relay: forced relay path, allowlist denial, exact bytes, app authorization and revoke");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    #[ignore = "isolated real endpoint restart and changed port lab"]
    async fn real_restart_updates_address_preserves_identity_and_permissions() {
        // Sandboxed CI can expose only loopback; exercise a real changed UDP
        // port there, or nonloopback private heartbeat hints where available.
        let ip: std::net::IpAddr = crate::p2p::enumerate_lan_ipv4()
            .first()
            .map(|a| a.parse().unwrap())
            .unwrap_or(std::net::Ipv4Addr::LOCALHOST.into());
        let make_pc = || async {
            let endpoint = Endpoint::builder(presets::Minimal)
                .secret_key(SecretKey::from_bytes(&[51; 32]))
                .alpns(vec![TRUSTED_ALPN.to_vec()])
                .relay_mode(RelayMode::Disabled)
                .clear_ip_transports()
                .bind_addr(SocketAddr::new(ip, 0))
                .unwrap()
                .bind()
                .await
                .unwrap();
            Arc::new(TrustedP2pNode {
                endpoint,
                allowed_relay: None,
            })
        };
        let first_pc = make_pc().await;
        let pc_id = first_pc.node_id();
        let old_socket = first_pc.endpoint.bound_sockets()[0];
        let phone = {
            let endpoint = Endpoint::builder(presets::Minimal)
                .secret_key(SecretKey::from_bytes(&[52; 32]))
                .relay_mode(RelayMode::Disabled)
                .clear_ip_transports()
                .bind_addr(SocketAddr::new(ip, 0))
                .unwrap()
                .bind()
                .await
                .unwrap();
            TrustedP2pNode {
                endpoint,
                allowed_relay: None,
            }
        };
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("share");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("hello.txt"), b"restart fixture").unwrap();
        let registry = temp.path().join("registry.json");
        let owner = Arc::new(Mutex::new(OwnerDeviceState::open(&registry).unwrap()));
        let sandbox = Arc::new(RwLock::new(Some(SharedSandbox::new(&root).unwrap())));
        let serving = tokio::spawn({
            let pc = first_pc.clone();
            let owner = owner.clone();
            let sandbox = sandbox.clone();
            async move { pc.serve(sandbox, owner).await }
        });
        let first_hints = PeerReachability {
            wire: 1,
            direct_addrs: vec![old_socket.to_string()],
            relay_url: None,
        };
        let session = if ip.is_loopback() {
            phone
                .connect_by_id(&pc_id.to_string(), &first_hints.direct_addrs)
                .await
                .unwrap()
        } else {
            phone
                .connect_by_reachability(&pc_id.to_string(), &first_hints)
                .await
                .unwrap()
        };
        let inv = owner.lock().await.issue_invite().unwrap();
        let req = session.request_pair(&inv.code, "phone").await.unwrap();
        owner
            .lock()
            .await
            .approve(&req, DevicePermissions::READ_ONLY)
            .unwrap();
        let ClaimResult::Granted { token, .. } = session.claim(&req).await.unwrap() else {
            panic!("claim failed")
        };
        assert_eq!(session.list(&token).await.unwrap().len(), 1);
        first_pc.close().await;
        serving.abort();
        let _ = serving.await;
        drop(first_pc);
        assert!(session.list(&token).await.is_err());
        // Reserve the old port so the restarted peer cannot unintentionally reuse it.
        let _old_port = std::net::UdpSocket::bind(old_socket).unwrap();
        let next_pc = make_pc().await;
        assert_eq!(next_pc.node_id(), pc_id);
        assert_ne!(next_pc.endpoint.bound_sockets()[0], old_socket);
        let owner = Arc::new(Mutex::new(OwnerDeviceState::open(&registry).unwrap()));
        let serving = tokio::spawn({
            let pc = next_pc.clone();
            let owner = owner.clone();
            async move { pc.serve(sandbox, owner).await }
        });
        phone.network_changed().await;
        let new_socket = next_pc.endpoint.bound_sockets()[0];
        let current_hints = PeerReachability {
            wire: 1,
            direct_addrs: vec![new_socket.to_string()],
            relay_url: None,
        };
        let reconnected = if ip.is_loopback() {
            phone
                .connect_by_id(&pc_id.to_string(), &current_hints.direct_addrs)
                .await
                .unwrap()
        } else {
            phone
                .connect_by_reachability(&pc_id.to_string(), &current_hints)
                .await
                .unwrap()
        };
        let dest = temp.path().join("reconnected.txt");
        let receipt = reconnected
            .download_with_receipt(&token, "hello.txt", &dest)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"restart fixture");
        assert!(receipt.transport.observed_direct);
        assert!(!receipt.transport.observed_relay);
        assert!(owner.lock().await.revoke(phone.node_id()).unwrap());
        assert!(reconnected.list(&token).await.is_err());
        next_pc.close().await;
        phone.close().await;
        serving.abort();
        println!("PASS endpoint restart with new IP port, fresh private hint, stable identity and persisted grant");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "actual QUIC malformed peer response lab"]
    async fn real_corrupt_peer_cannot_publish_over_existing_destination() {
        let fake = Arc::new(local_node(61).await);
        let phone = local_node(62).await;
        let target = fake
            .endpoint
            .bound_sockets()
            .into_iter()
            .find(|a| a.is_ipv4())
            .unwrap();
        let address = EndpointAddr::from_parts(fake.node_id(), [TransportAddr::Ip(target)]);
        let serving = tokio::spawn({
            let fake = fake.clone();
            async move {
                let conn = fake.endpoint.accept().await.unwrap().await.unwrap();
                let (mut send, mut recv) = conn.accept_bi().await.unwrap();
                assert!(matches!(
                    read_frame::<Request>(&mut recv, REQUEST_LIMIT)
                        .await
                        .unwrap(),
                    Request::Download { .. }
                ));
                write_frame(
                    &mut send,
                    &Response::FileData { size_bytes: 8 },
                    RESPONSE_LIMIT,
                )
                .await
                .unwrap();
                send.write_all(b"corrupted"[..8].as_ref()).await.unwrap();
                let sha256 = crate::integrity::sha256_hex(&Sha256::digest(b"original").into());
                write_frame(
                    &mut send,
                    &Response::FileComplete { sha256 },
                    RESPONSE_LIMIT,
                )
                .await
                .unwrap();
                send.finish().unwrap();
                let _ = conn.closed().await;
            }
        });
        let session = phone.connect(address).await.unwrap();
        let temp = tempfile::tempdir().unwrap();
        let destination = temp.path().join("document.txt");
        std::fs::write(&destination, b"previous verified file").unwrap();
        assert!(session
            .download("fixture", "document.txt", &destination)
            .await
            .is_err());
        assert_eq!(
            std::fs::read(&destination).unwrap(),
            b"previous verified file"
        );
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
        phone.close().await;
        fake.close().await;
        serving.abort();
        println!("PASS actual malformed same-length body fails digest verification; original destination intact");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires OS network-interface events; run in the protocol integration lab"]
    async fn real_local_quic_pair_read_and_revoke() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("shared");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("hello.txt"), b"trusted fixture").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(directory.path(), root.join("escape")).unwrap();
        let registry_path = directory.path().join("devices.json");
        let owner = Arc::new(Mutex::new(OwnerDeviceState::open(&registry_path).unwrap()));
        let sandbox = Arc::new(RwLock::new(Some(SharedSandbox::new(&root).unwrap())));
        let pc = Arc::new(local_node(11).await);
        let phone = local_node(12).await;
        let attacker = local_node(13).await;
        let direct = SocketAddr::new(
            "127.0.0.1".parse().unwrap(),
            pc.endpoint
                .bound_sockets()
                .into_iter()
                .find(|addr| addr.is_ipv4())
                .unwrap()
                .port(),
        );
        let addr = EndpointAddr::from_parts(pc.node_id(), [TransportAddr::Ip(direct)]);
        let serve = tokio::spawn({
            let pc = pc.clone();
            let owner = owner.clone();
            let sandbox = sandbox.clone();
            async move { pc.serve(sandbox, owner).await }
        });
        // Upgraded endpoint must never advertise the obsolete shared-token ALPN.
        for old in [b"p2p-doc-sync/1".as_slice(), b"p2p-doc-sync/2".as_slice()] {
            let legacy = timeout(
                Duration::from_secs(5),
                attacker.endpoint.connect(addr.clone(), old),
            )
            .await;
            assert!(!matches!(legacy, Ok(Ok(_))));
        }
        let phone_session = phone
            .connect_by_id(&pc.node_id().to_string(), &[direct.to_string()])
            .await
            .unwrap();
        let attacker_session = attacker.connect(addr).await.unwrap();
        assert!(phone_session.list("change-me-token").await.is_err());
        let invite = owner.lock().await.issue_invite().unwrap();
        let request = phone_session
            .request_pair(&invite.code, "Test phone")
            .await
            .unwrap();
        assert!(attacker_session
            .request_pair(&invite.code, "Other")
            .await
            .is_err());
        assert!(matches!(
            phone_session.claim(&request).await.unwrap(),
            ClaimResult::Waiting
        ));
        assert!(attacker_session.claim(&request).await.is_err());
        let pending = owner.lock().await.pending().unwrap();
        assert_eq!(pending.node_id, phone.node_id());
        owner
            .lock()
            .await
            .approve(&request, DevicePermissions::READ_ONLY)
            .unwrap();
        assert!(attacker_session.claim(&request).await.is_err());
        let ClaimResult::Granted { token, device } = phone_session.claim(&request).await.unwrap()
        else {
            panic!("approval required")
        };
        assert_eq!(device.node_id, phone.node_id());
        assert!(phone_session.claim(&request).await.is_err());
        assert!(attacker_session.list(&token).await.is_err());
        let list = phone_session.list(&token).await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].relative_path, "hello.txt");
        let out = directory.path().join("received.txt");
        let receipt = phone_session
            .download_with_receipt(&token, "hello.txt", &out)
            .await
            .unwrap();
        assert_eq!(receipt.size_bytes, 15);
        assert!(receipt.transport.observed_direct);
        assert!(!receipt.transport.observed_relay);
        assert_eq!(receipt.transport.last, SelectedPath::DirectIp);

        assert_eq!(std::fs::read(&out).unwrap(), b"trusted fixture");
        sample_local_transfers(
            &phone,
            pc.node_id(),
            &token,
            LabRoute::Direct(vec![direct.to_string()]),
            &root,
            directory.path(),
        )
        .await;
        assert!(phone_session
            .download(&token, "../devices.json", &out)
            .await
            .is_err());
        assert_eq!(std::fs::read(&out).unwrap(), b"trusted fixture");
        owner.lock().await.revoke(phone.node_id()).unwrap();
        assert!(phone_session.list(&token).await.is_err());
        assert!(phone_session
            .download(&token, "hello.txt", &out)
            .await
            .is_err());
        let reopened = DeviceRegistryStore::open(registry_path).unwrap();
        assert!(!reopened.authorize(phone.node_id(), &token, FileOperation::List));
        phone.close().await;
        attacker.close().await;
        pc.close().await;
        serve.abort();
    }
}
