use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use shared_core::protocol::{is_valid_access_token, DEFAULT_SERVER_QUOTA_BYTES};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanupSettings {
    pub auto_cleanup_enabled: bool,
    pub retention_days: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CleanupStore {
    version: u8,
    settings: CleanupSettings,
}

pub fn load_cleanup_settings(file: &Path) -> Result<Option<CleanupSettings>> {
    let meta = match fs::symlink_metadata(file) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 4096 {
        bail!("Invalid cleanup policy file");
    }
    let mut buf = Vec::new();
    File::open(file)?.take(4097).read_to_end(&mut buf)?;
    if buf.len() > 4096 {
        bail!("oversized cleanup policy");
    }
    let saved: CleanupStore = serde_json::from_slice(&buf).context("Invalid cleanup policy")?;
    if saved.version != 1 || !(1..=3650).contains(&saved.settings.retention_days) {
        bail!("Unsupported cleanup policy");
    }
    Ok(Some(saved.settings))
}

pub fn persist_cleanup_settings(file: &Path, settings: &CleanupSettings) -> Result<()> {
    if !(1..=3650).contains(&settings.retention_days) {
        bail!("Invalid cleanup retention");
    }
    let parent = file.parent().context("Invalid cleanup policy path")?;
    // Reject an unrelated pre-existing file type or symlink.
    let _ = load_cleanup_settings(file)?;
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(
        stage.as_file_mut(),
        &CleanupStore {
            version: 1,
            settings: settings.clone(),
        },
    )?;
    stage.as_file_mut().flush()?;
    stage.as_file().sync_all()?;
    stage.persist(file).map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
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
    fn cleanup_policy_is_atomic_validated_and_persistent() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cleanup.json");
        assert!(load_cleanup_settings(&file).unwrap().is_none());
        let good = CleanupSettings {
            auto_cleanup_enabled: false,
            retention_days: 19,
        };
        persist_cleanup_settings(&file, &good).unwrap();
        assert_eq!(load_cleanup_settings(&file).unwrap(), Some(good.clone()));
        let bad = CleanupSettings {
            auto_cleanup_enabled: true,
            retention_days: 0,
        };
        assert!(persist_cleanup_settings(&file, &bad).is_err());
        assert_eq!(load_cleanup_settings(&file).unwrap(), Some(good.clone()));
        fs::write(&file, b"corrupt").unwrap();
        assert!(load_cleanup_settings(&file).is_err());
        assert!(persist_cleanup_settings(&file, &good).is_err());
        assert_eq!(fs::read(file).unwrap(), b"corrupt");
    }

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
