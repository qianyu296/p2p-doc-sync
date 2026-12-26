use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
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
            auth_token: "change-me-token".to_string(),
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
    serde_json::from_str(&raw).unwrap_or_default()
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
