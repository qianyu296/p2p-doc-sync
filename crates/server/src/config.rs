use anyhow::{anyhow, bail, Context, Result};
use shared_core::protocol::{is_valid_access_token, DEFAULT_SERVER_QUOTA_BYTES};
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Clone)]
pub struct ServerConfig {
    pub listen_addr: SocketAddr,
    pub storage_dir: PathBuf,
    pub quota_bytes: u64,
    /// When enabled, files whose last-modified time (`mtime`) is older than
    /// `retention_days` (default 3) are periodically removed.
    pub auto_cleanup_enabled: bool,
    pub retention_days: i64,
    /// Master administrator bearer token; mobile devices use independent grants.
    pub auth_token: String,
}

impl ServerConfig {
    pub fn from_env() -> Result<Self> {
        let listen_addr = match std::env::var("ARCHIVE_LISTEN_ADDR") {
            Ok(value) => value,
            Err(std::env::VarError::NotPresent) => "127.0.0.1:8080".to_string(),
            Err(_) => bail!("ARCHIVE_LISTEN_ADDR must be a UTF-8 loopback address"),
        };
        let listen_addr = validate_listen_addr(&listen_addr)?;
        let auth_token = std::env::var("ARCHIVE_AUTH_TOKEN").map_err(|_| {
            anyhow!("ARCHIVE_AUTH_TOKEN is required; generate a new random credential")
        })?;
        if !is_valid_access_token(&auth_token) {
            bail!(
                "ARCHIVE_AUTH_TOKEN is invalid; use 32 OS-random bytes encoded as hex or base64url"
            );
        }
        Ok(Self {
            listen_addr,
            storage_dir: std::env::var("ARCHIVE_STORAGE_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("./data/archive")),
            quota_bytes: DEFAULT_SERVER_QUOTA_BYTES,
            auto_cleanup_enabled: std::env::var("ARCHIVE_AUTO_CLEANUP")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            retention_days: 3,
            auth_token,
        })
    }
}

fn validate_listen_addr(value: &str) -> Result<SocketAddr> {
    let addr: SocketAddr = value
        .parse()
        .context("ARCHIVE_LISTEN_ADDR must be an IP socket address")?;
    if !addr.ip().is_loopback() {
        bail!("Archive HTTP must listen on loopback; use a local HTTPS reverse proxy for remote access");
    }
    Ok(addr)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binds_only_to_loopback() {
        for good in ["127.0.0.1:8080", "[::1]:8080", "127.0.0.2:0"] {
            assert!(validate_listen_addr(good).is_ok());
        }
        for bad in [
            "0.0.0.0:8080",
            "[::]:8080",
            "192.168.1.6:8080",
            "localhost:8080",
            "bad",
        ] {
            assert!(validate_listen_addr(bad).is_err());
        }
    }
}
