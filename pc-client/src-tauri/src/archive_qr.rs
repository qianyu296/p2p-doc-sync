//! Short-lived in-memory handoff for an independent archive device credential.
//! The QR is generated directly from a server issuance result, never supplied
//! by the webview, logged, written to disk, or used to transfer administrators.
use qrcode::{render::svg, QrCode};
use serde::Serialize;
use shared_core::protocol::is_valid_access_token;
use std::time::{SystemTime, UNIX_EPOCH};

const SCHEMA: &str = "p2p-doc-sync/archive-config/v1";
const DISPLAY_SECS: u64 = 120;
#[derive(Serialize)]
struct ArchiveDelivery<'a> {
    schema: &'static str,
    server_url: &'a str,
    device_token: &'a str,
    expires_at: u64,
}

pub(crate) fn valid_independent_credential(device_token: &str, admin_token: &str) -> bool {
    device_token != admin_token && is_valid_access_token(device_token)
}

fn expiry_at(now: u64) -> Option<u64> { now.checked_add(DISPLAY_SECS) }

pub(crate) fn delivery_expiry() -> Result<u64, String> {
    SystemTime::now().duration_since(UNIX_EPOCH).ok()
        .and_then(|duration| expiry_at(duration.as_secs()))
        .ok_or_else(|| "本机时间异常，无法安全显示凭据；请刷新并撤销未交付凭据".into())
}

fn payload(server_url: &str, device_token: &str, admin_token: &str, expires_at: u64) -> Option<String> {
    if !valid_independent_credential(device_token, admin_token)
        || crate::config::validate_archive_url(server_url).is_err()
        || reqwest::Url::parse(server_url).ok()?.scheme() != "https" {
        return None;
    }
    serde_json::to_string(&ArchiveDelivery { schema: SCHEMA, server_url, device_token, expires_at }).ok()
}

pub(crate) fn render(server_url: &str, device_token: &str, admin_token: &str, expires_at: u64) -> Option<String> {
    let json = payload(server_url, device_token, admin_token, expires_at)?;
    let code = QrCode::new(json.as_bytes()).ok()?;
    Some(code.render::<svg::Color>().min_dimensions(260, 260).build())
}

#[cfg(test)]
mod tests {
    use super::*;
    const DEVICE: &str = "ca8b12659de347f087c20a91b36d5f4e235780cab149d6ef98c7231be05648fa";
    const ADMIN: &str = "de2730ab6f0c5812ae946f5b83c014de8a5971bf230fc647a9bde210c863f745";
    #[test]
    fn only_independent_https_credential_and_exact_expiry_in_payload() {
        let expires = expiry_at(1_700_000_000).unwrap();
        let json = payload("https://archive.example.test/path", DEVICE, ADMIN, expires).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value, serde_json::json!({"schema":SCHEMA,"server_url":"https://archive.example.test/path","device_token":DEVICE,"expires_at":1_700_000_120u64}));
        assert!(!json.contains(ADMIN));
        assert!(render("https://archive.example.test/path", DEVICE, ADMIN, expires).unwrap().contains("<svg"));
        assert!(payload("http://127.0.0.1:8000", DEVICE, ADMIN, expires).is_none());
        assert!(payload("https://user@archive.example.test", DEVICE, ADMIN, expires).is_none());
        assert!(payload("https://archive.example.test", ADMIN, ADMIN, expires).is_none());
        assert!(payload("https://archive.example.test", "short", ADMIN, expires).is_none());
        assert!(expiry_at(u64::MAX).is_none());
    }
}
