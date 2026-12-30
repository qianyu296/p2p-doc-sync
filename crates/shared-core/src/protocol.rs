use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Bootstrap credential policy. Provision from at least 32 OS-random bytes
/// (e.g. hex or unpadded base64url); format checks alone do not prove entropy.
/// A disabled/unconfigured credential is never allowed to authenticate.
pub fn is_valid_access_token(token: &str) -> bool {
    let bytes = token.as_bytes();
    if !(43..=128).contains(&bytes.len())
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
    {
        return false;
    }
    let mut seen = [false; 128];
    for &b in bytes {
        seen[b as usize] = true;
    }
    seen.iter().filter(|&&v| v).count() >= 12
}

#[cfg(test)]
mod credential_tests {
    use super::is_valid_access_token;
    #[test]
    fn credential_policy_rejects_invalid_and_obvious_weak_inputs() {
        for weak in [
            "",
            "change-me-token",
            "a",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "abcABC123_-",
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP ",
        ] {
            assert!(!is_valid_access_token(weak));
        }
        assert!(!is_valid_access_token(&"ab12_-".repeat(12)));
        assert!(!is_valid_access_token(&"abcdef0123456789".repeat(9)));
        assert!(is_valid_access_token(
            "a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3"
        ));
        assert!(is_valid_access_token(
            "G3hxSGd0qK0xJz8nr5Wv1Pky2YgCZqA0pM1P6dG37AA"
        ));
    }
}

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
    /// Bootstrap access credential. Per-device expiring pairing is planned separately.
    pub token: String,
    /// Optional server archive URL so scanning once also configures WAN fallback.
    #[serde(default)]
    pub server_url: Option<String>,
}

/// Private archive heartbeat reachability. Version 0 represents old clients
/// with no usable authenticated v1 transport hints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerReachability {
    #[serde(default)]
    pub wire: u8,
    #[serde(default)]
    pub direct_addrs: Vec<String>,
    #[serde(default)]
    pub relay_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerStatus {
    pub device_id: String,
    pub iroh_node_id: String,
    pub online: bool,
    pub last_seen: DateTime<Utc>,
    #[serde(default)]
    pub reachability: PeerReachability,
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
