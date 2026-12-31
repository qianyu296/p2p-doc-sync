//! Explicit local archive export: verify complete N bytes plus 32-byte trailer
//! before atomically publishing a new file inside the selected sandbox. An
//! existing file is NEVER replaced; select another destination to preserve it.
use crate::config::{
    archive_download_client, archive_download_url, require_saved_archive_settings, PcConfig,
};
use sha2::{Digest, Sha256};
use shared_core::{
    protocol::DEFAULT_SERVER_QUOTA_BYTES,
    sandbox::{SandboxError, STAGE_PREFIX},
    SharedSandbox,
};
use std::{io::ErrorKind, path::PathBuf};
use tokio::io::AsyncWriteExt;

fn target_must_be_absent(sandbox: &SharedSandbox, relative: &str) -> Result<(), String> {
    match sandbox.resolve_read(relative) {
        Ok(_) => Err("保存位置已有同名文件或文件夹。为保护原文件，请选择其他文件夹".into()),
        Err(SandboxError::Io(error)) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(_) => Err("所选保存位置或文件路径不安全，已拒绝操作".into()),
    }
}

struct TrailerVerifier {
    remaining: u64,
    hash: Sha256,
    trailer: Vec<u8>,
}
impl TrailerVerifier {
    fn new(size: u64) -> Self {
        Self {
            remaining: size,
            hash: Sha256::new(),
            trailer: Vec::with_capacity(32),
        }
    }
    /// Return only verified-format payload prefix; never write digest bytes.
    fn push<'a>(&mut self, chunk: &'a [u8]) -> Result<&'a [u8], String> {
        let count = self.remaining.min(chunk.len() as u64) as usize;
        let suffix = &chunk[count..];
        if self.trailer.len().saturating_add(suffix.len()) > 32 {
            return Err("服务器返回多余字节，未保存文件".into());
        }
        let payload = &chunk[..count];
        self.hash.update(payload);
        self.remaining -= count as u64;
        self.trailer.extend_from_slice(suffix);
        Ok(payload)
    }
    fn finish(self) -> Result<(), String> {
        if self.remaining != 0 || self.trailer.len() != 32 {
            return Err("下载未完整结束，未保存文件".into());
        }
        let digest: [u8; 32] = self.hash.finalize().into();
        if digest.as_slice() != self.trailer.as_slice() {
            return Err("文件 SHA-256 完整性校验失败，未保存文件".into());
        }
        Ok(())
    }
}

fn header_u64(headers: &reqwest::header::HeaderMap, name: &str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.parse().ok()
}
fn verified_size(headers: &reqwest::header::HeaderMap) -> Result<u64, String> {
    let invalid = || "服务器未提供完整性校验下载格式，已拒绝保存".to_string();
    if headers.get("x-p2p-integrity").and_then(|v| v.to_str().ok()) != Some("sha256-trailer-v1")
        || header_u64(headers, "x-p2p-file-offset") != Some(0)
        || !headers
            .get("x-p2p-version")
            .and_then(|v| v.to_str().ok())
            .is_some_and(shared_core::integrity::is_valid_sha256)
    {
        return Err(invalid());
    }
    let size = header_u64(headers, "x-p2p-file-size").ok_or_else(invalid)?;
    if size > DEFAULT_SERVER_QUOTA_BYTES {
        return Err("文件超过10GB本地下载上限，未保存文件".into());
    }
    if header_u64(headers, "content-length") != size.checked_add(32) {
        return Err(invalid());
    }
    Ok(size)
}

pub(crate) struct VerifiedDownload {
    stage: tempfile::NamedTempFile,
    sandbox: SharedSandbox,
    relative: String,
    pub(crate) bytes: u64,
}
impl VerifiedDownload {
    pub(crate) fn commit(self) -> Result<PathBuf, String> {
        target_must_be_absent(&self.sandbox, &self.relative)?;
        let target = self
            .sandbox
            .resolve_write(&self.relative)
            .map_err(|_| "保存路径不安全，已取消".to_string())?;
        // Atomic no-clobber also covers another file appearing after our
        // absence check. A busy/junction/hardlink/existing target never wins.
        self.stage.persist_noclobber(&target).map_err(|_| {
            "无法安全发布下载文件（同名文件可能已出现），原文件保持不变".to_string()
        })?;
        Ok(target)
    }
}

pub(crate) async fn download(
    cfg: &PcConfig,
    sandbox: SharedSandbox,
    relative: String,
) -> Result<VerifiedDownload, String> {
    require_saved_archive_settings(cfg)?;
    // No path or parent directories are created before verification.
    target_must_be_absent(&sandbox, &relative)?;
    let url = archive_download_url(&cfg.server_url, &relative)?;
    let mut response = archive_download_client()
        .map_err(|_| "无法初始化下载连接".to_string())?
        .get(url)
        .bearer_auth(&cfg.auth_token)
        .send()
        .await
        .map_err(|_| "连接存档服务器失败，未保存文件".to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "存档下载失败（HTTP {}），未保存文件",
            response.status().as_u16()
        ));
    }
    let size = verified_size(response.headers())?;
    // The temporary stage is in the user-selected destination root, with a
    // reserved name excluded from all shared file listings.
    target_must_be_absent(&sandbox, &relative)?;
    let stage = tempfile::Builder::new()
        .prefix(STAGE_PREFIX)
        .tempfile_in(sandbox.root())
        .map_err(|_| "无法创建下载临时文件，请检查磁盘权限和空间".to_string())?;
    let mut file = tokio::fs::File::from_std(
        stage
            .as_file()
            .try_clone()
            .map_err(|_| "无法打开下载临时文件".to_string())?,
    );
    let mut verifier = TrailerVerifier::new(size);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "下载中断，未保存文件".to_string())?
    {
        let data = verifier.push(&chunk)?;
        file.write_all(data)
            .await
            .map_err(|_| "无法写入下载临时文件，未保存文件".to_string())?;
    }
    verifier.finish()?;
    file.flush()
        .await
        .map_err(|_| "无法保存已下载文件，原文件保持不变".to_string())?;
    file.sync_all()
        .await
        .map_err(|_| "无法安全保存已下载文件，原文件保持不变".to_string())?;
    drop(file);
    Ok(VerifiedDownload {
        stage,
        sandbox,
        relative,
        bytes: size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trailer_verifies_fragmentation_and_rejects_truncation_tamper_excess() {
        let data = b"verified file";
        let digest = Sha256::digest(data);
        let all = [data.as_slice(), digest.as_slice()].concat();
        for split in 0..=all.len() {
            let mut v = TrailerVerifier::new(data.len() as u64);
            let out = [
                v.push(&all[..split]).unwrap(),
                v.push(&all[split..]).unwrap(),
            ]
            .concat();
            assert_eq!(&out, data);
            assert!(v.finish().is_ok());
        }
        let mut v = TrailerVerifier::new(data.len() as u64);
        v.push(&all[..all.len() - 1]).unwrap();
        assert!(v.finish().is_err());
        let mut bad = all.clone();
        bad[0] ^= 1;
        let mut v = TrailerVerifier::new(data.len() as u64);
        v.push(&bad).unwrap();
        assert!(v.finish().is_err());
        let mut excess = all;
        excess.push(0);
        let mut v = TrailerVerifier::new(data.len() as u64);
        assert!(v.push(&excess).is_err());
        let mut empty = TrailerVerifier::new(0);
        assert!(empty.push(&Sha256::digest([])).unwrap().is_empty());
        assert!(empty.finish().is_ok());
    }
    #[test]
    fn verified_commit_never_clobbers_existing_or_late_file() {
        let root = tempfile::tempdir().unwrap();
        let sandbox = SharedSandbox::new(root.path()).unwrap();
        std::fs::write(root.path().join("existing"), b"original").unwrap();
        assert!(target_must_be_absent(&sandbox, "existing").is_err());
        assert!(target_must_be_absent(&sandbox, "../escape").is_err());
        let stage = tempfile::Builder::new()
            .prefix(STAGE_PREFIX)
            .tempfile_in(root.path())
            .unwrap();
        std::fs::write(stage.path(), b"verified").unwrap();
        let pending = VerifiedDownload {
            stage,
            sandbox: sandbox.clone(),
            relative: "late".into(),
            bytes: 8,
        };
        std::fs::write(root.path().join("late"), b"newer").unwrap();
        assert!(pending.commit().is_err());
        assert_eq!(std::fs::read(root.path().join("late")).unwrap(), b"newer");
        let stage = tempfile::Builder::new()
            .prefix(STAGE_PREFIX)
            .tempfile_in(root.path())
            .unwrap();
        std::fs::write(stage.path(), b"verified").unwrap();
        let output = VerifiedDownload {
            stage,
            sandbox,
            relative: "nested/文件.txt".into(),
            bytes: 8,
        }
        .commit()
        .unwrap();
        assert_eq!(std::fs::read(output).unwrap(), b"verified");
    }
    #[tokio::test]
    async fn real_http_verified_archive_only_and_failure_preserves_destination() {
        use std::io::{Read, Write};
        fn server(data: &[u8], mode: &str) -> (PcConfig, std::thread::JoinHandle<String>) {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let data = data.to_vec();
            let mode = mode.to_owned();
            let handle = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut req = Vec::new();
                let mut part = [0; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut part).unwrap();
                    assert!(n > 0);
                    req.extend_from_slice(&part[..n]);
                }
                let digest = Sha256::digest(&data);
                let mut body = [data.as_slice(), digest.as_slice()].concat();
                if mode == "bad" {
                    body[0] ^= 1;
                }
                if mode == "truncated" {
                    body.pop();
                }
                let header=format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nx-p2p-integrity: sha256-trailer-v1\r\nx-p2p-file-size: {}\r\nx-p2p-file-offset: 0\r\nx-p2p-version: {}\r\nConnection: close\r\n\r\n",data.len()+32,data.len(),"a".repeat(64));
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
                String::from_utf8(req)
                    .unwrap()
                    .lines()
                    .next()
                    .unwrap()
                    .to_owned()
            });
            let cfg = PcConfig {
                server_url: format!("http://{addr}"),
                auth_token: "ca8b12659de347f087c20a91b36d5f4e235780cab149d6ef98c7231be05648fa"
                    .into(),
                ..PcConfig::default()
            };
            (cfg, handle)
        }
        let root = tempfile::tempdir().unwrap();
        let sandbox = SharedSandbox::new(root.path()).unwrap();
        for mode in ["bad", "truncated"] {
            let (cfg, server) = server(b"fixture data", mode);
            assert!(download(&cfg, sandbox.clone(), "nested/中文.txt".into())
                .await
                .is_err());
            assert!(server
                .join()
                .unwrap()
                .starts_with("GET /api/files/download-verified/nested/"));
            assert!(!root.path().join("nested").exists());
            assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
        }
        let (cfg, server) = server(b"fixture data", "valid");
        let file = download(&cfg, sandbox.clone(), "nested/中文.txt".into())
            .await
            .unwrap();
        assert!(server
            .join()
            .unwrap()
            .starts_with("GET /api/files/download-verified/nested/"));
        assert_eq!(file.bytes, 12);
        let output = file.commit().unwrap();
        assert_eq!(std::fs::read(output).unwrap(), b"fixture data");
        assert!(target_must_be_absent(&sandbox, "nested/中文.txt").is_err());
    }
}
