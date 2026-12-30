use crate::protocol::{DownloadRoute, FileEntry, PeerStatus};
use crate::sandbox::SharedSandbox;
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use iroh::{Endpoint, NodeAddr, NodeId};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::RwLock;
use tracing::{info, warn};

/// ALPN protocol identifier for our file-sync QUIC streams.
pub const FILE_SYNC_ALPN: &[u8] = b"p2p-doc-sync/1";
const MAX_HEADER_BYTES: usize = 1024 * 1024; // 1 MiB header cap

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum P2pRequest {
    ListFiles {
        token: String,
    },
    DownloadFile {
        relative_path: String,
        token: String,
    },
    UploadToMobileDir {
        filename: String,
        size_bytes: u64,
        token: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum P2pResponse {
    FileList {
        files: Vec<FileEntry>,
    },
    FileData {
        size_bytes: u64,
    },
    UploadOk {
        saved_path: String,
        size_bytes: u64,
    },
    Error {
        message: String,
    },
}

/// Wrapper around `iroh::Endpoint` shared by both the Windows PC client
/// and the Flutter mobile Rust core.
pub struct P2pNode {
    endpoint: Endpoint,
}

impl P2pNode {
    pub async fn bind() -> Result<Self> {
        let endpoint = Endpoint::builder()
            .alpns(vec![FILE_SYNC_ALPN.to_vec()])
            .bind()
            .await?;
        Ok(Self { endpoint })
    }

    /// Bind using a platform-protected, persisted key. The caller owns
    /// secure key storage and migration; never serialize a key in QR data.
    pub async fn bind_with_secret_key(secret_key: iroh::SecretKey) -> Result<Self> {
        let endpoint = Endpoint::builder()
            .secret_key(secret_key)
            .alpns(vec![FILE_SYNC_ALPN.to_vec()])
            .bind()
            .await?;
        Ok(Self { endpoint })
    }

    pub async fn bind_with_secret_bytes(bytes: &[u8; 32]) -> Result<Self> {
        Self::bind_with_secret_key(iroh::SecretKey::from_bytes(bytes)).await
    }

    pub fn node_id_string(&self) -> String {
        self.endpoint.node_id().to_string()
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Returns real reachable LAN socket addresses (replacing wildcard `0.0.0.0`
    /// with enumerated IPv4 interface addresses) for offline LAN QR codes.
    pub fn local_addrs(&self) -> Vec<String> {
        let (v4, v6) = self.endpoint.bound_sockets();
        let port = v4.port();
        let mut addrs = Vec::new();
        if v4.ip().is_unspecified() {
            for ip in enumerate_lan_ipv4() {
                addrs.push(format!("{ip}:{port}"));
            }
        }
        if addrs.is_empty() && !v4.ip().is_unspecified() {
            addrs.push(v4.to_string());
        }
        if let Some(v6_addr) = v6 {
            if !v6_addr.ip().is_unspecified() {
                addrs.push(v6_addr.to_string());
            }
        }
        if addrs.is_empty() {
            addrs.push(v4.to_string());
        }
        addrs
    }

    /// Starts accepting incoming `iroh` QUIC connections on the PC side,
    /// enforcing `expected_token` and `SharedSandbox` directory isolation.
    pub async fn serve(
        &self,
        sandbox: Arc<RwLock<Option<SharedSandbox>>>,
        expected_token: Arc<RwLock<String>>,
    ) {
        while let Some(incoming) = self.endpoint.accept().await {
            let sb = sandbox.clone();
            let token = expected_token.clone();
            tokio::spawn(async move {
                let conn = match incoming.await {
                    Ok(c) => c,
                    Err(err) => {
                        warn!("incoming P2P connection failed: {err}");
                        return;
                    }
                };
                info!(
                    "accepted P2P connection from {}",
                    conn.remote_node_id()
                        .map(|id| id.to_string())
                        .unwrap_or_default()
                );
                while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                    let sb_inner = sb.clone();
                    let tok_inner = token.read().await.clone();
                    tokio::spawn(async move {
                        if let Err(err) =
                            handle_stream(&mut send, &mut recv, &sb_inner, &tok_inner).await
                        {
                            warn!("P2P stream error: {err}");
                        }
                        let _ = send.finish();
                    });
                }
            });
        }
    }

    /// Connects to a remote peer (PC) by its `NodeId` and optional LAN socket addresses.
    pub async fn connect(&self, node_id_str: &str, lan_addrs: &[String]) -> Result<P2pSession> {
        let node_id = NodeId::from_str(node_id_str).context("invalid iroh NodeId")?;
        let parsed_addrs: Vec<SocketAddr> = lan_addrs
            .iter()
            .filter_map(|s| s.parse::<SocketAddr>().ok())
            .collect();
        let addr = NodeAddr::from_parts(node_id, None, parsed_addrs);
        let conn = self.endpoint.connect(addr, FILE_SYNC_ALPN).await?;
        Ok(P2pSession { conn })
    }
}

pub struct P2pSession {
    conn: iroh::endpoint::Connection,
}

impl P2pSession {
    pub async fn list_files(&self, token: &str) -> Result<Vec<FileEntry>> {
        let (mut send, mut recv) = self.conn.open_bi().await?;
        write_frame(
            &mut send,
            &P2pRequest::ListFiles {
                token: token.to_string(),
            },
        )
        .await?;
        send.finish()?;

        match read_frame::<P2pResponse>(&mut recv).await? {
            P2pResponse::FileList { files } => Ok(files),
            P2pResponse::Error { message } => Err(anyhow!(message)),
            _ => Err(anyhow!("unexpected response for list_files")),
        }
    }

    pub async fn download_file(
        &self,
        relative_path: &str,
        token: &str,
        dest_path: &Path,
    ) -> Result<u64> {
        let (mut send, mut recv) = self.conn.open_bi().await?;
        write_frame(
            &mut send,
            &P2pRequest::DownloadFile {
                relative_path: relative_path.to_string(),
                token: token.to_string(),
            },
        )
        .await?;
        send.finish()?;

        match read_frame::<P2pResponse>(&mut recv).await? {
            P2pResponse::FileData { size_bytes } => {
                if let Some(parent) = dest_path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                let mut file = tokio::fs::File::create(dest_path).await?;
                copy_download_body(&mut recv, &mut file, size_bytes).await
            }
            P2pResponse::Error { message } => Err(anyhow!(message)),
            _ => Err(anyhow!("unexpected response for download_file")),
        }
    }

    pub async fn upload_to_mobile_dir(&self, local_path: &Path, token: &str) -> Result<String> {
        let filename = local_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow!("invalid local filename"))?
            .to_string();
        let meta = tokio::fs::metadata(local_path).await?;
        let size_bytes = meta.len();

        let (mut send, mut recv) = self.conn.open_bi().await?;
        write_frame(
            &mut send,
            &P2pRequest::UploadToMobileDir {
                filename,
                size_bytes,
                token: token.to_string(),
            },
        )
        .await?;

        let mut file = tokio::fs::File::open(local_path).await?;
        tokio::io::copy(&mut file, &mut send).await?;
        send.finish()?;

        match read_frame::<P2pResponse>(&mut recv).await? {
            P2pResponse::UploadOk { saved_path, .. } => Ok(saved_path),
            P2pResponse::Error { message } => Err(anyhow!(message)),
            _ => Err(anyhow!("unexpected response for upload_to_mobile_dir")),
        }
    }
}

/// Check the byte count declared in the P2P response, not the potentially
/// stale archive listing. Incomplete streams must fail so the client can try
/// its next route instead of opening a truncated file.
pub(crate) async fn copy_download_body<R, W>(reader: &mut R, writer: &mut W, size_bytes: u64) -> Result<u64>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut remaining = size_bytes;
    let mut buffer = vec![0_u8; 64 * 1024];
    while remaining > 0 {
        let read_len = remaining.min(buffer.len() as u64) as usize;
        let count = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            reader.read(&mut buffer[..read_len]),
        )
        .await
        .context("P2P download stalled")??;
        if count == 0 {
            return Err(anyhow!(
                "incomplete P2P download: received {} of {size_bytes} bytes",
                size_bytes - remaining
            ));
        }
        writer.write_all(&buffer[..count]).await?;
        remaining -= count as u64;
    }
    writer.flush().await?;
    Ok(size_bytes)
}

async fn handle_stream<S, R>(
    send: &mut S,
    recv: &mut R,
    sandbox_lock: &RwLock<Option<SharedSandbox>>,
    expected_token: &str,
) -> Result<()>
where
    S: tokio::io::AsyncWrite + Unpin,
    R: tokio::io::AsyncRead + Unpin,
{
    let req: P2pRequest = read_frame(recv).await?;
    let req_token = match &req {
        P2pRequest::ListFiles { token }
        | P2pRequest::DownloadFile { token, .. }
        | P2pRequest::UploadToMobileDir { token, .. } => token.as_str(),
    };

    if !crate::protocol::is_valid_access_token(expected_token) || req_token != expected_token {
        write_frame(
            send,
            &P2pResponse::Error {
                message: "unauthorized P2P token".to_string(),
            },
        )
        .await?;
        return Ok(());
    }

    let sandbox = {
        let guard = sandbox_lock.read().await;
        guard.clone()
    };
    let Some(sb) = sandbox else {
        write_frame(
            send,
            &P2pResponse::Error {
                message: "PC shared directory is not configured".to_string(),
            },
        )
        .await?;
        return Ok(());
    };

    match req {
        P2pRequest::ListFiles { .. } => {
            let files = list_sandbox_files(sb.root())?;
            write_frame(send, &P2pResponse::FileList { files }).await?;
        }
        P2pRequest::DownloadFile { relative_path, .. } => {
            let Ok(resolved) = sb.resolve_read(&relative_path) else {
                write_frame(
                    send,
                    &P2pResponse::Error {
                        message: "file not found or outside shared directory".to_string(),
                    },
                )
                .await?;
                return Ok(());
            };
            let meta = tokio::fs::metadata(&resolved).await?;
            write_frame(
                send,
                &P2pResponse::FileData {
                    size_bytes: meta.len(),
                },
            )
            .await?;
            let mut file = tokio::fs::File::open(&resolved).await?;
            tokio::io::copy(&mut file, send).await?;
        }
        P2pRequest::UploadToMobileDir {
            filename,
            size_bytes,
            ..
        } => {
            let Ok(dest) = sb.resolve_mobile_upload(&filename) else {
                write_frame(
                    send,
                    &P2pResponse::Error {
                        message: "invalid upload filename".to_string(),
                    },
                )
                .await?;
                return Ok(());
            };
            let mut file = tokio::fs::File::create(&dest).await?;
            let copied = tokio::io::copy(&mut recv.take(size_bytes), &mut file).await?;
            let rel = dest
                .strip_prefix(sb.root())
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or(filename);
            write_frame(
                send,
                &P2pResponse::UploadOk {
                    saved_path: rel,
                    size_bytes: copied,
                },
            )
            .await?;
        }
    }

    Ok(())
}

pub fn list_sandbox_files(root: &Path) -> Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for item in std::fs::read_dir(&dir)? {
            let item = item?;
            let path = item.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                let Ok(rel) = path.strip_prefix(root) else {
                    continue;
                };
                let Ok(meta) = std::fs::metadata(&path) else {
                    continue;
                };
                let modified_at: DateTime<Utc> = meta
                    .modified()
                    .map(Into::into)
                    .unwrap_or_else(|_| Utc::now());
                entries.push(FileEntry {
                    relative_path: rel.to_string_lossy().replace('\\', "/"),
                    size_bytes: meta.len(),
                    modified_at,
                    is_dir: false,
                });
            }
        }
    }
    Ok(entries)
}

async fn write_frame<W, T>(writer: &mut W, value: &T) -> Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
    T: Serialize,
{
    let json = serde_json::to_vec(value)?;
    let len = u32::try_from(json.len()).context("frame header too large")?;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&json).await?;
    Ok(())
}

async fn read_frame<T>(reader: &mut (impl tokio::io::AsyncRead + Unpin)) -> Result<T>
where
    T: for<'de> Deserialize<'de>,
{
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_HEADER_BYTES {
        return Err(anyhow!("frame header exceeds limit"));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

/// Enumerates usable local LAN IPv4 addresses, prioritizing real physical NICs
/// over virtual switches / proxy TUN adapters (e.g. Clash Meta `198.18.x.x`).
pub fn enumerate_lan_ipv4() -> Vec<String> {
    let mut primary = Vec::new();
    let mut secondary = Vec::new();

    for iface in netdev::get_interfaces() {
        let name_lower = iface.name.to_lowercase();
        let desc_lower = iface
            .friendly_name
            .as_deref()
            .unwrap_or("")
            .to_lowercase();
        let is_virtual = name_lower.contains("vmware")
            || name_lower.contains("vethernet")
            || name_lower.contains("virtual")
            || name_lower.contains("meta")
            || name_lower.contains("clash")
            || name_lower.contains("loopback")
            || desc_lower.contains("vmware")
            || desc_lower.contains("vethernet")
            || desc_lower.contains("hyper-v")
            || desc_lower.contains("meta")
            || desc_lower.contains("tun");

        for ipv4 in iface.ipv4 {
            let ip = ipv4.addr();
            if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
                continue;
            }
            let octets = ip.octets();
            // Skip RFC 2544 benchmarking range (198.18.0.0/15) commonly used by proxy TUNs.
            if octets[0] == 198 && (octets[1] == 18 || octets[1] == 19) {
                continue;
            }
            let s = ip.to_string();
            if is_virtual {
                if !secondary.contains(&s) {
                    secondary.push(s);
                }
            } else if !primary.contains(&s) {
                primary.push(s);
            }
        }
    }

    primary.extend(secondary);
    primary
}

/// Chooses the best download route given current network state:
/// LAN direct -> WAN P2P (if PC is online) -> Server 10GB archive fallback.
pub fn select_download_route(has_lan_peer: bool, pc_status: Option<&PeerStatus>) -> DownloadRoute {
    if has_lan_peer {
        return DownloadRoute::LanDirect;
    }
    if pc_status.is_some_and(|p| p.online) {
        return DownloadRoute::WanP2p;
    }
    DownloadRoute::ServerArchive
}


#[cfg(test)]
mod download_tests {
    use super::*;

    #[tokio::test]
    async fn unconfigured_and_weak_p2p_credentials_fail_closed() {
        let sandbox = RwLock::new(None::<SharedSandbox>);
        let strong = "a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3";
        for (expected, supplied, authorized) in [
            ("", "", false),
            ("change-me-token", "change-me-token", false),
            (strong, "wrong", false),
            (strong, strong, true),
        ] {
            let (mut client, server) = tokio::io::duplex(4096);
            let (mut recv, mut send) = tokio::io::split(server);
            write_frame(&mut client, &P2pRequest::ListFiles { token: supplied.to_string() }).await.unwrap();
            handle_stream(&mut send, &mut recv, &sandbox, expected).await.unwrap();
            let response: P2pResponse = read_frame(&mut client).await.unwrap();
            match response {
                P2pResponse::Error { message } => {
                    assert_eq!(message.contains("unauthorized"), !authorized);
                }
                _ => panic!("no sandbox configured, expected an error"),
            }
        }
    }

    #[tokio::test]
    async fn complete_body_uses_declared_length() {
        let mut input: &[u8] = b"hello";
        let mut output = Vec::new();
        assert_eq!(copy_download_body(&mut input, &mut output, 5).await.unwrap(), 5);
        assert_eq!(&output, b"hello");
    }

    #[tokio::test]
    async fn truncated_body_is_not_success() {
        let mut input: &[u8] = b"short";
        let mut output = Vec::new();
        let result = copy_download_body(&mut input, &mut output, 10).await;
        assert!(result.unwrap_err().to_string().contains("incomplete P2P download"));
    }

    #[tokio::test]
    async fn zero_byte_document_is_valid() {
        let mut input: &[u8] = b"";
        let mut output = Vec::new();
        assert_eq!(copy_download_body(&mut input, &mut output, 0).await.unwrap(), 0);
        assert!(output.is_empty());
    }
}
