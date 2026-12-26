use shared_core::protocol::DEFAULT_SERVER_QUOTA_BYTES;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub listen_addr: String,
    pub storage_dir: PathBuf,
    pub quota_bytes: u64,
    /// When enabled, files whose last-modified time (`mtime`) is older than
    /// `retention_days` (default 3) are periodically removed.
    pub auto_cleanup_enabled: bool,
    pub retention_days: i64,
    /// Shared bearer token for PC & mobile API authentication.
    pub auth_token: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen_addr: std::env::var("ARCHIVE_LISTEN_ADDR")
                .unwrap_or_else(|_| "0.0.0.0:8080".to_string()),
            storage_dir: std::env::var("ARCHIVE_STORAGE_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("./data/archive")),
            quota_bytes: DEFAULT_SERVER_QUOTA_BYTES,
            auto_cleanup_enabled: std::env::var("ARCHIVE_AUTO_CLEANUP")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            retention_days: 3,
            auth_token: std::env::var("ARCHIVE_AUTH_TOKEN")
                .unwrap_or_else(|_| "change-me-token".to_string()),
        }
    }
}
