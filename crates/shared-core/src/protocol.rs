use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// 10 GiB default server archive quota.
pub const DEFAULT_SERVER_QUOTA_BYTES: u64 = 10 * 1024 * 1024 * 1024;
/// Trigger a low-space warning at 90% usage.
pub const QUOTA_WARN_RATIO: f64 = 0.90;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative path inside the shared root or server archive.
    pub relative_path: String,
    pub size_bytes: u64,
    /// Used for 3-day cleanup checks on the server.
    pub modified_at: DateTime<Utc>,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaStatus {
    pub used_bytes: u64,
    pub limit_bytes: u64,
    pub warning_reached: bool,
    pub is_full: bool,
}

impl QuotaStatus {
    pub fn from_usage(used_bytes: u64, limit_bytes: u64) -> Self {
        let ratio = if limit_bytes == 0 {
            1.0
        } else {
            used_bytes as f64 / limit_bytes as f64
        };
        Self {
            used_bytes,
            limit_bytes,
            warning_reached: ratio >= QUOTA_WARN_RATIO,
            is_full: used_bytes >= limit_bytes,
        }
    }
}

/// Payload encoded into the PC's LAN QR code for offline mobile pairing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanQrPayload {
    pub version: u8,
    pub device_name: String,
    /// iroh NodeId (base32/hex public key) for QUIC P2P & LAN direct dial.
    pub iroh_node_id: String,
    /// Direct LAN socket addresses (e.g. "192.168.1.6:4433") for offline discovery.
    pub lan_addrs: Vec<String>,
    /// Short-lived pairing token verified on handshake.
    pub token: String,
    /// Optional server archive URL so scanning once also configures WAN fallback.
    #[serde(default)]
    pub server_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerStatus {
    pub device_id: String,
    pub iroh_node_id: String,
    pub online: bool,
    pub last_seen: DateTime<Utc>,
}

/// Preferred download path chosen by the mobile core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadRoute {
    /// Same LAN direct connection (fastest, zero internet needed).
    LanDirect,
    /// Cross-network P2P hole-punching via iroh when PC is online.
    WanP2p,
    /// Fallback to the 10GB server archive when PC is offline.
    ServerArchive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UploadTarget {
    /// Silent background sync to the 10GB server archive.
    ServerArchive,
    /// Direct LAN upload into the PC's `MobileUploads/` directory.
    PcMobileUploads,
}
