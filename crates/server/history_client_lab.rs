//! Standalone GUI-free test of the exact desktop history transport module.
extern crate self as shared_core;
#[path = "../history_client.rs"]
mod history_client;
#[path = "../integrity.rs"]
pub mod integrity;
#[derive(serde::Serialize, serde::Deserialize)]
pub struct QuotaStatus {
    used_bytes: u64,
    limit_bytes: u64,
    warning_reached: bool,
    is_full: bool,
}
mod config {
    use std::time::Duration;
    #[derive(Clone)]
    pub struct PcConfig {
        pub server_url: String,
        pub auth_token: String,
    }
    pub fn validate_archive_settings(url: &str, token: &str) -> Result<(), String> {
        if url.starts_with("http://127.0.0.1:") && token.len() == 64 {
            Ok(())
        } else {
            Err("isolated fixture only".into())
        }
    }
    // The production history transport calls the saved-config guard. This
    // isolated harness has no persisted config, so enforce its existing
    // loopback-only and credential-length policy through the same adapter.
    pub fn require_saved_archive_settings(cfg: &PcConfig) -> Result<(), String> {
        validate_archive_settings(&cfg.server_url, &cfg.auth_token)
    }
    pub fn archive_client() -> Result<reqwest::Client, reqwest::Error> {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
    }
    pub fn archive_upload_client() -> Result<reqwest::Client, reqwest::Error> {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(60))
            .build()
    }
}
#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let cfg = config::PcConfig {
        server_url: a[1].clone(),
        auth_token: a[2].clone(),
    };
    let page = history_client::list(&cfg, None, None)
        .await
        .expect("history list");
    assert!(page.versions.iter().any(|v| v.id == a[3]));
    if a.get(4).is_some_and(|mode| mode == "purge") {
        let size = page.versions.iter().find(|v| v.id == a[3]).unwrap().size_bytes;
        let (view, intent) = history_client::preview_purge(&cfg, a[3].clone())
            .await
            .expect("history purge preview");
        let serialized = serde_json::to_value(view).unwrap();
        let nonce = serialized["nonce"].as_str().unwrap();
        assert!(intent.matches(nonce, &cfg));
        let different = config::PcConfig {
            server_url: cfg.server_url.clone(),
            auth_token: "0".repeat(64),
        };
        assert!(!intent.matches(nonce, &different));
        assert!(!intent.matches("wrong", &cfg));
        assert!(!serialized.to_string().contains(&cfg.auth_token));
        assert!(serialized.get("confirmation").is_none());
        let unchanged = history_client::list(&cfg, None, None).await.expect("history before purge");
        assert_eq!(unchanged.total_records, page.total_records);
        let result = history_client::purge(&cfg, intent).await.expect("explicit history purge");
        assert_eq!(result.history_used_bytes, page.history_used_bytes - size);
        assert_eq!(result.total_records, page.total_records - 1);
        let refreshed = history_client::list(&cfg, None, None).await.expect("history after purge");
        assert!(!refreshed.versions.iter().any(|v| v.id == a[3]));
        assert_eq!(refreshed.history_used_bytes, result.history_used_bytes);
        println!("PASS exact desktop history purge preview, scope binding and capacity refresh");
        return;
    }
    let (view, intent) = history_client::preview(&cfg, a[3].clone())
        .await
        .expect("history preview");
    let serialized = serde_json::to_value(view).unwrap();
    let nonce = serialized["nonce"].as_str().unwrap();
    assert!(intent.matches(nonce, &cfg));
    let different = config::PcConfig {
        server_url: cfg.server_url.clone(),
        auth_token: "0".repeat(64),
    };
    assert!(!intent.matches(nonce, &different));
    assert!(!intent.matches("wrong", &cfg));
    assert!(!serialized.to_string().contains(&cfg.auth_token));
    let _ = history_client::restore(&cfg, intent)
        .await
        .expect("history restore");
    println!("PASS exact desktop history list, intended preview, scope binding and restore");
}

