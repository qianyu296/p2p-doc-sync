use crate::config::{archive_client, archive_upload_client, validate_archive_settings, PcConfig};
use serde::{Deserialize, Serialize};
use shared_core::{
    integrity::{is_valid_sha256, sha256_hex},
    QuotaStatus,
};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HistoryVersion {
    pub id: String,
    pub relative_path: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub saved_at: i64,
    pub reason: String,
}
impl HistoryVersion {
    fn validate(&self) -> Result<(), String> {
        if !is_valid_sha256(&self.id)
            || !is_valid_sha256(&self.sha256)
            || self.relative_path.is_empty()
            || self.relative_path.len() > 4096
            || !matches!(
                self.reason.as_str(),
                "delete" | "replace" | "cleanup" | "restore"
            )
        {
            return Err("历史版本响应不符合预期".into());
        }
        Ok(())
    }
}
#[derive(Deserialize, Serialize)]
pub struct HistoryPage {
    pub versions: Vec<HistoryVersion>,
    pub next_after: Option<String>,
    pub history_used_bytes: u64,
    pub history_limit_bytes: u64,
    pub total_records: usize,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum TargetVersion {
    Absent,
    Present { version: String },
}
#[derive(Deserialize)]
struct ServerPreview {
    version: HistoryVersion,
    current: TargetVersion,
    current_size_bytes: u64,
}
#[derive(Serialize)]
pub struct PreviewView {
    nonce: String,
    version: HistoryVersion,
    current_exists: bool,
    current_size_bytes: u64,
}
pub struct Intent {
    nonce: String,
    url: String,
    token: String,
    id: String,
    expected: TargetVersion,
    created: Instant,
}
impl Intent {
    pub fn matches(&self, nonce: &str, cfg: &PcConfig) -> bool {
        self.nonce == nonce
            && self.url == cfg.server_url
            && self.token == cfg.auth_token
            && self.created.elapsed() <= Duration::from_secs(120)
    }
}
fn status_error(status: reqwest::StatusCode) -> String {
    match status.as_u16() {
        401 | 403 => "仅归档管理员可查看和恢复历史版本".into(),
        404 => "历史版本不存在或服务器尚未支持历史恢复".into(),
        409 => "目标文件已变化，请重新查看恢复预览".into(),
        507 => "归档或历史空间不足，原文件保持不变".into(),
        503 => "服务器正在处理其他任务，请稍后重试".into(),
        _ => "历史操作未能完成，请刷新确认文件状态".into(),
    }
}
async fn bounded_json<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<T, String> {
    if !response.status().is_success() {
        return Err(status_error(response.status()));
    }
    if response.content_length().is_some_and(|v| v > limit as u64) {
        return Err("历史响应过大".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "读取历史响应失败".to_string())?
    {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err("历史响应过大".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| "历史响应格式不符合预期".into())
}
fn root(cfg: &PcConfig) -> Result<String, String> {
    validate_archive_settings(&cfg.server_url, &cfg.auth_token)?;
    Ok(format!(
        "{}/api/admin/history",
        cfg.server_url.trim_end_matches('/')
    ))
}
pub async fn list(
    cfg: &PcConfig,
    after: Option<String>,
    path: Option<String>,
) -> Result<HistoryPage, String> {
    let root = root(cfg)?;
    if after.as_deref().is_some_and(|s| !is_valid_sha256(s))
        || path
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > 4096)
    {
        return Err("无效历史查询".into());
    }
    let mut query = vec![("limit", "30".to_string())];
    if let Some(after) = after {
        query.push(("after", after));
    }
    if let Some(path) = path {
        query.push(("path", path));
    }
    let response = archive_client()
        .map_err(|_| "历史客户端暂不可用".to_string())?
        .get(root)
        .query(&query)
        .bearer_auth(&cfg.auth_token)
        .send()
        .await
        .map_err(|_| "无法连接归档服务".to_string())?;
    let page: HistoryPage = bounded_json(response, 2 * 1024 * 1024).await?;
    if page.versions.len() > 30
        || page.total_records > 10_000
        || page
            .next_after
            .as_deref()
            .is_some_and(|v| !is_valid_sha256(v))
    {
        return Err("历史分页格式不符合预期".into());
    }
    for v in &page.versions {
        v.validate()?;
    }
    Ok(page)
}
pub async fn preview(cfg: &PcConfig, id: String) -> Result<(PreviewView, Intent), String> {
    if !is_valid_sha256(&id) {
        return Err("无效历史版本".into());
    }
    let response = archive_client()
        .map_err(|_| "历史客户端暂不可用".to_string())?
        .get(format!("{}/{id}/preview", root(cfg)?))
        .bearer_auth(&cfg.auth_token)
        .send()
        .await
        .map_err(|_| "无法连接归档服务".to_string())?;
    let preview: ServerPreview = bounded_json(response, 64 * 1024).await?;
    preview.version.validate()?;
    if preview.version.id != id
        || matches!(&preview.current,TargetVersion::Present{version} if !is_valid_sha256(version))
    {
        return Err("历史预览与所选版本不匹配".into());
    }
    let nonce = sha256_hex(&rand::random::<[u8; 32]>());
    let view = PreviewView {
        nonce: nonce.clone(),
        version: preview.version,
        current_exists: matches!(preview.current, TargetVersion::Present { .. }),
        current_size_bytes: preview.current_size_bytes,
    };
    let intent = Intent {
        nonce,
        url: cfg.server_url.clone(),
        token: cfg.auth_token.clone(),
        expected: preview.current,
        id,
        created: Instant::now(),
    };
    Ok((view, intent))
}
pub async fn restore(cfg: &PcConfig, intent: Intent) -> Result<QuotaStatus, String> {
    let response = archive_upload_client()
        .map_err(|_| "恢复客户端暂不可用".to_string())?
        .post(format!("{}/{}/restore", root(cfg)?, intent.id))
        .bearer_auth(&cfg.auth_token)
        .json(&serde_json::json!({"expected_current":intent.expected}))
        .send()
        .await
        .map_err(|_| "恢复请求中断，先刷新存档再重试".to_string())?;
    bounded_json(response, 64 * 1024).await
}


#[derive(Deserialize)]
struct ServerPurgePreview {
    version: HistoryVersion,
    confirmation: String,
}
#[derive(Serialize)]
pub struct PurgePreviewView {
    nonce: String,
    version: HistoryVersion,
}
pub struct PurgeIntent {
    nonce: String,
    url: String,
    token: String,
    id: String,
    confirmation: String,
    created: Instant,
}
impl PurgeIntent {
    pub fn matches(&self, nonce: &str, cfg: &PcConfig) -> bool {
        self.nonce == nonce
            && self.url == cfg.server_url
            && self.token == cfg.auth_token
            && self.created.elapsed() <= Duration::from_secs(120)
    }
}
#[derive(Serialize, Deserialize)]
pub struct PurgeStatus {
    pub history_used_bytes: u64,
    pub history_limit_bytes: u64,
    pub total_records: usize,
}
pub async fn preview_purge(
    cfg: &PcConfig,
    id: String,
) -> Result<(PurgePreviewView, PurgeIntent), String> {
    if !is_valid_sha256(&id) {
        return Err("无效历史版本".into());
    }
    let response = archive_client()
        .map_err(|_| "历史客户端暂不可用".to_string())?
        .get(format!("{}/{id}/purge-preview", root(cfg)?))
        .bearer_auth(&cfg.auth_token)
        .send()
        .await
        .map_err(|_| "无法连接归档服务".to_string())?;
    let preview: ServerPurgePreview = bounded_json(response, 64 * 1024).await?;
    preview.version.validate()?;
    if preview.version.id != id || !is_valid_sha256(&preview.confirmation) {
        return Err("历史删除预览与所选版本不匹配".into());
    }
    let nonce = sha256_hex(&rand::random::<[u8; 32]>());
    let view = PurgePreviewView {
        nonce: nonce.clone(),
        version: preview.version,
    };
    let intent = PurgeIntent {
        nonce,
        url: cfg.server_url.clone(),
        token: cfg.auth_token.clone(),
        confirmation: preview.confirmation,
        id,
        created: Instant::now(),
    };
    Ok((view, intent))
}
pub async fn purge(cfg: &PcConfig, intent: PurgeIntent) -> Result<PurgeStatus, String> {
    let response = archive_client()
        .map_err(|_| "历史客户端暂不可用".to_string())?
        .post(format!("{}/{}/purge", root(cfg)?, intent.id))
        .bearer_auth(&cfg.auth_token)
        .json(&serde_json::json!({"confirmation": intent.confirmation}))
        .send()
        .await
        .map_err(|_| "历史删除请求中断，请先刷新历史再确认".to_string())?;
    if response.status().as_u16() == 409 {
        return Err("历史版本已变化，请刷新历史并重新预览删除".into());
    }
    let status: PurgeStatus = bounded_json(response, 64 * 1024).await?;
    if status.total_records > 10_000 {
        return Err("历史容量响应不符合预期".into());
    }
    Ok(status)
}
