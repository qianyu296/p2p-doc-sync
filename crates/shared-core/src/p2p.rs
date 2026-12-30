//! Shared routing/listing/stream helpers. The obsolete shared-token v1
//! transport has been retired; only trusted_p2p exposes a network protocol.
use crate::protocol::{DownloadRoute, FileEntry, PeerStatus};
use crate::sandbox::SharedSandbox;
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Check the byte count declared in the P2P response, not the potentially
/// stale archive listing. Incomplete streams must fail so the client can try
/// its next route instead of opening a truncated file.
#[cfg(test)]
pub(crate) async fn copy_download_body<R, W>(
    reader: &mut R,
    writer: &mut W,
    size_bytes: u64,
) -> Result<u64>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    Ok(
        copy_download_body_with_sample(reader, writer, size_bytes, || {})
            .await?
            .0,
    )
}

/// Observe the selected transport at bounded read intervals; samples are not
/// a byte-accounting claim about the underlying multipath QUIC packets.
pub(crate) async fn copy_download_body_with_sample<R, W>(
    reader: &mut R,
    writer: &mut W,
    size_bytes: u64,
    mut sample: impl FnMut(),
) -> Result<(u64, [u8; 32])>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    sample();
    let mut remaining = size_bytes;
    let mut hash = Sha256::new();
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
        hash.update(&buffer[..count]);
        remaining -= count as u64;
        sample();
    }
    writer.flush().await?;
    sample();
    Ok((size_bytes, hash.finalize().into()))
}

pub fn list_sandbox_files(root: &Path) -> Result<Vec<FileEntry>> {
    list_desktop_sandbox(&SharedSandbox::new(root)?, 10_000)
}

pub fn list_existing_sandbox(sb: &SharedSandbox, max_entries: usize) -> Result<Vec<FileEntry>> {
    listing_from_metadata(sb, sb.walk_file_metadata(max_entries)?)
}
pub fn list_desktop_sandbox(sb: &SharedSandbox, max_entries: usize) -> Result<Vec<FileEntry>> {
    listing_from_metadata(sb, sb.walk_desktop_metadata(max_entries)?)
}
fn listing_from_metadata(
    sb: &SharedSandbox,
    metadata: Vec<(std::path::PathBuf, std::fs::Metadata)>,
) -> Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    for (path, meta) in metadata {
        let rel = path
            .strip_prefix(sb.root())?
            .to_string_lossy()
            .replace('\\', "/");
        entries.push(FileEntry {
            relative_path: rel,
            size_bytes: meta.len(),
            modified_at: meta
                .modified()
                .map(Into::into)
                .unwrap_or_else(|_| Utc::now()),
            is_dir: false,
        });
    }
    Ok(entries)
}

/// Enumerates usable local LAN IPv4 addresses, prioritizing real physical NICs
/// over virtual switches / proxy TUN adapters (e.g. Clash Meta `198.18.x.x`).
pub fn enumerate_lan_ipv4() -> Vec<String> {
    let mut primary = Vec::new();
    let mut secondary = Vec::new();

    for iface in netdev::get_interfaces() {
        let name_lower = iface.name.to_lowercase();
        let desc_lower = iface.friendly_name.as_deref().unwrap_or("").to_lowercase();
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
    async fn complete_body_uses_declared_length() {
        let mut input: &[u8] = b"hello";
        let mut output = Vec::new();
        assert_eq!(
            copy_download_body(&mut input, &mut output, 5)
                .await
                .unwrap(),
            5
        );
        assert_eq!(&output, b"hello");
    }

    #[tokio::test]
    async fn truncated_body_is_not_success() {
        let mut input: &[u8] = b"short";
        let mut output = Vec::new();
        let result = copy_download_body(&mut input, &mut output, 10).await;
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("incomplete P2P download"));
    }

    #[tokio::test]
    async fn zero_byte_document_is_valid() {
        let mut input: &[u8] = b"";
        let mut output = Vec::new();
        assert_eq!(
            copy_download_body(&mut input, &mut output, 0)
                .await
                .unwrap(),
            0
        );
        assert!(output.is_empty());
    }
}
