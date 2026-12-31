use crate::identity::{identity_directory, protect_bytes, unprotect_bytes};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use shared_core::protocol::is_valid_access_token;
use std::{
    fs,
    io::{Read, Write},
    net::IpAddr,
    path::{Path, PathBuf},
};

const CONFIG_VERSION: u32 = 1;
const CONFIG_MAX_BYTES: u64 = 64 * 1024;
const ARCHIVE_PURPOSE: &str = "p2p-doc-sync/archive-admin/v1";

/// Runtime only. The administrator credential never serializes through
/// a generic config or frontend IPC response.
#[derive(Clone)]
pub struct PcConfig {
    pub shared_dir: Option<String>,
    pub server_url: String,
    pub auth_token: String,
    pub relay_url: String,
    pub autostart_enabled: bool,
    pub sync_paused: bool,
    pub device_id: String,
    pub config_read_only: bool,
}

impl Default for PcConfig {
    fn default() -> Self {
        let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "windows-pc".to_string());
        Self {
            shared_dir: None,
            server_url: "http://127.0.0.1:8080".to_string(),
            auth_token: String::new(),
            relay_url: String::new(),
            autostart_enabled: false,
            sync_paused: false,
            device_id: host,
            config_read_only: false,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct StoredConfig {
    #[serde(default)]
    version: Option<u32>,
    shared_dir: Option<String>,
    server_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auth_token: Option<String>, // read-only migration from old format
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive_token_dpapi: Option<Vec<u8>>,
    #[serde(default)]
    relay_url: String,
    autostart_enabled: bool,
    #[serde(default)]
    sync_paused: bool,
    device_id: String,
}

#[derive(Serialize, Deserialize)]
struct ProtectedArchive {
    purpose: String,
    server_url: String,
    auth_token: String,
}

fn config_file_path() -> Result<PathBuf> {
    Ok(identity_directory()?.join("config.json"))
}

pub fn load_config() -> PcConfig {
    read_or_preserve(config_file_path().and_then(|path| load_at(&path)))
}

fn read_or_preserve(result: Result<PcConfig>) -> PcConfig {
    match result {
        Ok(cfg) => cfg,
        Err(_) => {
            tracing::warn!("desktop configuration unavailable; preserving original file read-only");
            PcConfig {
                config_read_only: true,
                ..PcConfig::default()
            }
        }
    }
}

fn load_at(path: &Path) -> Result<PcConfig> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(PcConfig::default()),
        Err(e) => return Err(e.into()),
    };
    let mut raw = Vec::new();
    file.take(CONFIG_MAX_BYTES + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > CONFIG_MAX_BYTES {
        bail!("desktop configuration oversized");
    }
    let disk: StoredConfig = serde_json::from_slice(&raw)?;
    let mut cfg = PcConfig {
        shared_dir: disk.shared_dir,
        server_url: disk.server_url,
        auth_token: String::new(),
        relay_url: disk.relay_url,
        autostart_enabled: disk.autostart_enabled,
        sync_paused: disk.sync_paused,
        device_id: disk.device_id,
        config_read_only: false,
    };
    if validate_archive_url(&cfg.server_url).is_err() {
        cfg.server_url.clear();
    }
    match disk.version {
        Some(CONFIG_VERSION) => {
            // The protected payload binds the token to its exact origin and
            // purpose. A missing/corrupt/mismatched blob never uses legacy data.
            if let Some(encrypted) = disk.archive_token_dpapi {
                let decrypted = unprotect_bytes(&encrypted)
                    .and_then(|bytes| Ok(serde_json::from_slice::<ProtectedArchive>(&bytes)?));
                if let Ok(record) = decrypted {
                    if record.purpose == ARCHIVE_PURPOSE
                        && record.server_url == cfg.server_url
                        && validate_archive_settings(&record.server_url, &record.auth_token).is_ok()
                    {
                        cfg.auth_token = record.auth_token;
                    }
                }
            }
            if disk.auth_token.is_some() {
                // Never retain a plaintext token alongside the protected one.
                if save_at(path, &cfg).is_err() {
                    cfg.auth_token.clear();
                    tracing::warn!("desktop credential migration failed; archive access disabled");
                }
            }
        }
        None => {
            // Only the unversioned legacy file can migrate. First durably write
            // the encrypted configuration, then allow its credential in RAM.
            if disk.archive_token_dpapi.is_none() {
                if let Some(token) = disk.auth_token {
                    if validate_archive_settings(&cfg.server_url, &token).is_ok() {
                        cfg.auth_token = token;
                    }
                }
            }
            if save_at(path, &cfg).is_err() {
                cfg.auth_token.clear();
                tracing::warn!("desktop credential migration failed; archive access disabled");
            }
        }
        Some(_) => bail!("unsupported desktop configuration version"),
    }
    Ok(cfg)
}

fn save_at(path: &Path, cfg: &PcConfig) -> Result<()> {
    if cfg.config_read_only {
        bail!("配置不可读，已禁止覆盖原配置，请备份修复并重启");
    }

    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("desktop configuration path invalid"))?;
    fs::create_dir_all(parent)?;
    let protected = if cfg.auth_token.is_empty() {
        None
    } else {
        validate_archive_settings(&cfg.server_url, &cfg.auth_token).map_err(|e| anyhow!(e))?;
        let record = ProtectedArchive {
            purpose: ARCHIVE_PURPOSE.into(),
            server_url: cfg.server_url.clone(),
            auth_token: cfg.auth_token.clone(),
        };
        let plain = serde_json::to_vec(&record)?;
        Some(protect_bytes(&plain)?)
    };
    let disk = StoredConfig {
        version: Some(CONFIG_VERSION),
        shared_dir: cfg.shared_dir.clone(),
        server_url: cfg.server_url.clone(),
        auth_token: None,
        archive_token_dpapi: protected,
        relay_url: cfg.relay_url.clone(),
        autostart_enabled: cfg.autostart_enabled,
        sync_paused: cfg.sync_paused,
        device_id: cfg.device_id.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&disk)?;
    if bytes.len() as u64 > CONFIG_MAX_BYTES {
        bail!("desktop configuration oversized");
    }
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    stage.write_all(&bytes)?;
    stage.as_file().sync_all()?;
    stage.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub fn save_config(cfg: &PcConfig) -> Result<()> {
    save_at(&config_file_path()?, cfg)
}

pub fn validate_archive_url(value: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(value).map_err(|_| "请填写有效的服务器 URL".to_string())?;
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("服务器 URL 不能包含凭据、查询参数或片段".to_string());
    }
    let loopback = url
        .host_str()
        .and_then(|host| {
            host.trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<IpAddr>()
                .ok()
        })
        .is_some_and(|ip| ip.is_loopback());
    if url.scheme() == "https" || (url.scheme() == "http" && loopback) {
        Ok(())
    } else {
        Err("远程存档服务器必须使用 HTTPS；HTTP 仅允许本机回环 IP".to_string())
    }
}

pub fn validate_archive_settings(url: &str, token: &str) -> Result<(), String> {
    validate_archive_url(url)?;
    if !is_valid_access_token(token) {
        return Err("访问 Token 未配置或不符合要求，请使用随机生成的安全 Token".to_string());
    }
    Ok(())
}

/// Saved configuration only; never infer archive access from unsaved inputs or
/// the default loopback URL. LAN P2P is independent of archive credentials.
pub fn archive_is_configured(cfg: &PcConfig) -> bool {
    !cfg.config_read_only && validate_archive_settings(&cfg.server_url, &cfg.auth_token).is_ok()
}

pub const ARCHIVE_SETUP_REQUIRED: &str = "当前为纯局域网 P2P 模式；如需存档服务，请先在设置 → 高级连接设置 → 存档服务保存管理员配置";

pub fn require_saved_archive_settings(cfg: &PcConfig) -> Result<(), String> {
    if archive_is_configured(cfg) { Ok(()) } else { Err(ARCHIVE_SETUP_REQUIRED.into()) }
}

/// Encode every archive path component exactly once. Never let a filename
/// become a URL fragment/query or let dot segments change the target.
pub fn archive_file_url(base: &str, relative: &str) -> Result<reqwest::Url, String> {
    archive_url_for(base, relative, false)
}

pub fn archive_download_url(base: &str, relative: &str) -> Result<reqwest::Url, String> {
    archive_url_for(base, relative, true)
}

fn archive_url_for(base: &str, relative: &str, verified_download: bool) -> Result<reqwest::Url, String> {
    validate_archive_url(base)?;
    let mut url = reqwest::Url::parse(base).map_err(|e| e.to_string())?;
    let relative = relative.trim_start_matches('/');
    let segments: Vec<_> = relative.split('/').collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == ".." || s.contains('\\'))
    {
        return Err("无效归档路径".into());
    }
    {
        let mut target=url.path_segments_mut().map_err(|_| "无效归档 URL")?;
        target.pop_if_empty().extend(["api", "files"]);
        if verified_download { target.push("download-verified"); }
        target.extend(segments);
    }
    Ok(url)
}

pub fn archive_client() -> Result<reqwest::Client, reqwest::Error> {
    // Reuse connection pool/TLS sessions, not credentials. Each request
    // independently validates and supplies its target URL and bearer.
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let built = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .read_timeout(std::time::Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let _ = CLIENT.set(built.clone());
    Ok(CLIENT.get().cloned().unwrap_or(built))
}

/// Deliberate user-driven archive download: enough time for a slow 10 GiB
/// transfer with bounded stalled connections and no credential redirects.
pub fn archive_download_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .read_timeout(std::time::Duration::from_secs(30))
        .timeout(std::time::Duration::from_secs(6 * 3600))
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

fn build_upload_http_client(
    read_timeout: std::time::Duration,
    total_timeout: std::time::Duration,
) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .tcp_keepalive(std::time::Duration::from_secs(30))
        .tcp_keepalive_interval(std::time::Duration::from_secs(10))
        .tcp_keepalive_retries(3)
        .read_timeout(read_timeout)
        .timeout(total_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

/// Full-file verification can be silent while hashing and preserving
/// history, and the remote version may differ greatly in size from the
/// current source. Use a generous finite budget rather than deriving it from
/// the local size. TCP keepalive detects dead sockets much sooner; HTTP read
/// and total budgets still bound a live but stalled proxy/server.
pub fn archive_upload_client() -> Result<reqwest::Client, reqwest::Error> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let built = build_upload_http_client(
        std::time::Duration::from_secs(25 * 60),
        std::time::Duration::from_secs(30 * 60),
    )?;
    let _ = CLIENT.set(built.clone());
    Ok(CLIENT.get().cloned().unwrap_or(built))
}

/// Chunk transfers send at most 4 MiB and need not wait for full-file
/// verification. A separate pool applies an appropriately shorter read cap
/// (the server permits 60 s to receive a chunk).
pub fn archive_upload_chunk_client() -> Result<reqwest::Client, reqwest::Error> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let built = build_upload_http_client(
        std::time::Duration::from_secs(75),
        std::time::Duration::from_secs(120),
    )?;
    let _ = CLIENT.set(built.clone());
    Ok(CLIENT.get().cloned().unwrap_or(built))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_mode_requires_valid_saved_credentials_and_readable_config() {
        let mut cfg=PcConfig::default();
        assert!(!archive_is_configured(&cfg));
        assert_eq!(require_saved_archive_settings(&cfg).unwrap_err(), ARCHIVE_SETUP_REQUIRED);
        cfg.server_url="https://archive.example.test".into();
        cfg.auth_token="short".into();
        assert!(!archive_is_configured(&cfg));
        cfg.auth_token="ca8b12659de347f087c20a91b36d5f4e235780cab149d6ef98c7231be05648fa".into();
        assert!(archive_is_configured(&cfg));
        cfg.config_read_only=true;
        assert!(!archive_is_configured(&cfg));
        cfg.config_read_only=false;
        cfg.server_url="http://example.test".into();
        assert!(!archive_is_configured(&cfg));
        cfg.server_url="http://127.0.0.1:8080".into();
        assert!(archive_is_configured(&cfg));
    }

    #[test]
    fn corrupt_configuration_is_never_overwritten_by_fallback_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let original = b"{ corrupt configuration retaining old content";
        fs::write(&path, original).unwrap();
        let mut cfg = read_or_preserve(load_at(&path));
        assert!(cfg.config_read_only);
        cfg.sync_paused = true;
        assert!(save_at(&path, &cfg).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!read_or_preserve(load_at(&dir.path().join("missing.json"))).config_read_only);
    }

    #[test]
    fn remote_archive_requires_https() {
        for good in [
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
            "https://archive.example.test",
        ] {
            assert!(validate_archive_url(good).is_ok());
        }
        for bad in [
            "http://192.168.1.6:8080",
            "http://example.test",
            "http://localhost:8080",
            "https://user:password@example.test",
            "https://archive.example.test/?token=secret",
            "file:///tmp",
        ] {
            assert!(validate_archive_url(bad).is_err());
        }
    }
    #[test]
    fn archive_delete_url_encodes_filename_segments_without_ambiguity() {
        let base = "https://archive.example.test/root/";
        let url = archive_file_url(base, "folder/report#2?100% 中文.pdf").unwrap();
        assert_eq!(url.as_str(), "https://archive.example.test/root/api/files/folder/report%232%3F100%25%20%E4%B8%AD%E6%96%87.pdf");
        assert!(url.query().is_none() && url.fragment().is_none());
        assert!(archive_file_url(base, "a/../b").is_err());
        assert!(archive_file_url(base, "a//b").is_err());
        assert!(archive_file_url(base, "a/./b").is_err());
        assert_ne!(
            archive_file_url(base, "report#2").unwrap(),
            archive_file_url(base, "report").unwrap()
        );
        assert!(archive_file_url(base, "%2e%2e")
            .unwrap()
            .as_str()
            .ends_with("%252e%252e"));
    }
    #[test]
    fn unconfigured_default_cannot_connect() {
        let cfg = PcConfig::default();
        assert!(cfg.auth_token.is_empty());
        assert!(validate_archive_settings(&cfg.server_url, &cfg.auth_token).is_err());
    }

    const TOKEN: &str = "a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3";
    #[test]
    fn legacy_desktop_token_is_migrated_to_bound_dpapi_without_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "server_url": "https://archive.example.test", "auth_token": TOKEN,
                "shared_dir": "documents", "autostart_enabled": true, "device_id": "fixture"
            }))
            .unwrap(),
        )
        .unwrap();
        let loaded = load_at(&path).unwrap();
        assert_eq!(loaded.auth_token, TOKEN);
        assert_eq!(loaded.shared_dir.as_deref(), Some("documents"));
        let mut paused = loaded.clone();
        paused.sync_paused = true;
        save_at(&path, &paused).unwrap();
        assert!(load_at(&path).unwrap().sync_paused);
        let stored = fs::read_to_string(&path).unwrap();
        assert!(!stored.contains(TOKEN));
        assert!(!stored.contains("\"auth_token\""));
        assert!(stored.contains("archive_token_dpapi"));
        assert_eq!(load_at(&path).unwrap().auth_token, TOKEN);
        let mut edited: serde_json::Value = serde_json::from_str(&stored).unwrap();
        edited["server_url"] = serde_json::json!("https://different.example.test");
        fs::write(&path, serde_json::to_vec(&edited).unwrap()).unwrap();
        assert!(load_at(&path).unwrap().auth_token.is_empty());
    }
    #[test]
    fn malformed_protected_config_cannot_fall_back_to_legacy_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "version": 1, "server_url": "https://archive.example.test", "auth_token": TOKEN,
                "archive_token_dpapi": [1,2,3], "shared_dir": null,
                "autostart_enabled": false, "device_id": "fixture"
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(load_at(&path).unwrap().auth_token.is_empty());
        assert!(!fs::read_to_string(&path).unwrap().contains(TOKEN));
    }
}

