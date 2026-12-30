use serde::{Deserialize, Serialize};
use std::{net::IpAddr, path::PathBuf};
use shared_core::protocol::is_valid_access_token;

#[derive(Clone, Serialize, Deserialize)]
pub struct PcConfig {
    pub shared_dir: Option<String>,
    pub server_url: String,
    pub auth_token: String,
    pub autostart_enabled: bool,
    pub device_id: String,
}

impl Default for PcConfig {
    fn default() -> Self {
        let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "windows-pc".to_string());
        Self {
            shared_dir: None,
            server_url: "http://127.0.0.1:8080".to_string(),
            auth_token: String::new(),
            autostart_enabled: false,
            device_id: host,
        }
    }
}

pub fn config_file_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("p2p-doc-sync").join("config.json")
}

pub fn load_config() -> PcConfig {
    let path = config_file_path();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return PcConfig::default();
    };
    let mut cfg: PcConfig = serde_json::from_str(&raw).unwrap_or_default();
    // Migration is fail-closed: do not silently reuse old weak credentials or
    // redirect a credential configured for a different origin to localhost.
    if !is_valid_access_token(&cfg.auth_token) {
        cfg.auth_token.clear();
    }
    if validate_archive_url(&cfg.server_url).is_err() {
        cfg.server_url.clear();
    }
    cfg
}

pub fn save_config(cfg: &PcConfig) -> anyhow::Result<()> {
    let path = config_file_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(cfg)?;
    std::fs::write(path, json)?;
    Ok(())
}

pub fn validate_archive_url(value: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(value)
        .map_err(|_| "请填写有效的服务器 URL".to_string())?;
    if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some()
        || url.query().is_some() || url.fragment().is_some() {
        return Err("服务器 URL 不能包含凭据、查询参数或片段".to_string());
    }
    let loopback = url.host_str().and_then(|host|
        host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().ok()
    ).is_some_and(|ip| ip.is_loopback());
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

pub fn archive_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_archive_requires_https() {
        for good in ["http://127.0.0.1:8080", "http://[::1]:8080", "https://archive.example.test"] {
            assert!(validate_archive_url(good).is_ok());
        }
        for bad in ["http://192.168.1.6:8080", "http://example.test", "http://localhost:8080", "https://user:password@example.test", "https://archive.example.test/?token=secret", "file:///tmp"] {
            assert!(validate_archive_url(bad).is_err());
        }
    }
    #[test]
    fn unconfigured_default_cannot_connect() {
        let cfg = PcConfig::default();
        assert!(cfg.auth_token.is_empty());
        assert!(validate_archive_settings(&cfg.server_url, &cfg.auth_token).is_err());
    }
}
