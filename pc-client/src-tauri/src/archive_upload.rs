//! Desktop resumable upload transport. Journal completion remains the caller's
//! responsibility and is only possible after a successful final commit.
use serde::Deserialize;
use shared_core::integrity::{is_valid_sha256, sha256_bytes};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const CHUNK_BYTES: usize = 4 * 1024 * 1024;
#[derive(Debug, Clone, Copy)]
pub(crate) enum UploadTransferError {
    Http(u16),
    Network,
    Protocol,
    SourceChanged,
    Conflict,
}

#[derive(Deserialize)]
struct Progress {
    id: String,
    offset: u64,
    size_bytes: u64,
    #[serde(default)]
    completed: bool,
}
impl Progress {
    fn valid(&self, size: u64, expected_id: Option<&str>, expected_offset: Option<u64>) -> bool {
        is_valid_sha256(&self.id)
            && self.size_bytes == size
            && self.offset <= size
            && expected_id.is_none_or(|id| id == self.id)
            && expected_offset.is_none_or(|offset| offset == self.offset)
    }
}
#[derive(Clone, Copy, serde::Serialize)]
pub(crate) struct UploadProgress {
    pub acknowledged_bytes: u64,
    pub total_bytes: u64,
    pub resumed_bytes: u64,
    pub phase: &'static str,
}

pub(crate) struct Outcome {
    pub response: Option<reqwest::Response>,
    pub resumed_bytes: u64,
}

async fn checked(response: reqwest::Response) -> Result<reqwest::Response, UploadTransferError> {
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(UploadTransferError::Http(response.status().as_u16()))
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn upload(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    file: &mut tokio::fs::File,
    path: &str,
    size: u64,
    digest: &str,
    base_sha256: Option<&str>,
    expected_base_version: Option<&str>,
    mut report: impl FnMut(UploadProgress) + Send,
) -> Result<Outcome, UploadTransferError> {
    let root = format!("{}/api/files/upload-resume", base.trim_end_matches('/'));
    let mut body = serde_json::json!({"path":path,"size_bytes":size,"sha256":digest,"guarded":true,"base_sha256":base_sha256});
    // Leave the new field absent for normal uploads to preserve old-server compatibility.
    if let Some(version) = expected_base_version {
        body["expected_base_version"] = serde_json::Value::String(version.into());
    }
    let start = client
        .post(format!("{root}/start"))
        .bearer_auth(token)
        .json(&body)
        .timeout(Duration::from_secs(4 * 3600))
        .send()
        .await
        .map_err(|_| UploadTransferError::Network)?;
    if start.status().as_u16() == 409 {
        return Err(UploadTransferError::Conflict);
    }
    let progress = checked(start)
        .await?
        .json::<Progress>()
        .await
        .map_err(|_| UploadTransferError::Protocol)?;
    if !progress.valid(size, None, None) {
        return Err(UploadTransferError::Protocol);
    }
    if progress.completed {
        if progress.offset != size {
            return Err(UploadTransferError::Protocol);
        }
        let (current_size, current_digest) =
            shared_core::integrity::hash_open_file_and_rewind(file)
                .await
                .map_err(|_| UploadTransferError::SourceChanged)?;
        if current_size != size || current_digest != digest {
            return Err(UploadTransferError::SourceChanged);
        }
        report(UploadProgress {
            acknowledged_bytes: size,
            total_bytes: size,
            resumed_bytes: size,
            phase: "complete",
        });
        return Ok(Outcome {
            response: None,
            resumed_bytes: size,
        });
    }
    let id = progress.id;
    let resumed_bytes = progress.offset;
    let mut offset = resumed_bytes;
    report(UploadProgress {
        acknowledged_bytes: offset,
        total_bytes: size,
        resumed_bytes,
        phase: "uploading",
    });
    file.seek(std::io::SeekFrom::Start(offset))
        .await
        .map_err(|_| UploadTransferError::SourceChanged)?;
    let mut buffer = vec![0u8; CHUNK_BYTES];
    while offset < size {
        let count = (size - offset).min(CHUNK_BYTES as u64) as usize;
        file.read_exact(&mut buffer[..count])
            .await
            .map_err(|_| UploadTransferError::SourceChanged)?;
        let bytes = buffer[..count].to_vec();
        let block_digest = sha256_bytes(&bytes);
        let response = client
            .post(format!("{root}/chunk/{id}"))
            .bearer_auth(token)
            .query(&[("offset", offset)])
            .header("Content-Length", count)
            .header("X-P2P-SHA256", block_digest)
            .body(bytes)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|_| UploadTransferError::Network)?;
        let next = checked(response)
            .await?
            .json::<Progress>()
            .await
            .map_err(|_| UploadTransferError::Protocol)?;
        let expected = offset
            .checked_add(count as u64)
            .ok_or(UploadTransferError::Protocol)?;
        if next.completed || !next.valid(size, Some(&id), Some(expected)) {
            return Err(UploadTransferError::Protocol);
        }
        offset = next.offset;
        report(UploadProgress {
            acknowledged_bytes: offset,
            total_bytes: size,
            resumed_bytes,
            phase: "uploading",
        });
    }
    // Check the same opened source handle; final server hash still detects
    // same-sized edits or altered bytes mid-upload.
    if file
        .metadata()
        .await
        .map_err(|_| UploadTransferError::SourceChanged)?
        .len()
        != size
    {
        return Err(UploadTransferError::SourceChanged);
    }
    report(UploadProgress {
        acknowledged_bytes: size,
        total_bytes: size,
        resumed_bytes,
        phase: "verifying",
    });
    let response = client
        .post(format!("{root}/finish/{id}"))
        .bearer_auth(token)
        .timeout(Duration::from_secs(4 * 3600))
        .send()
        .await
        .map_err(|_| UploadTransferError::Network)?;
    if response.status().as_u16() == 409 {
        return Err(UploadTransferError::Conflict);
    }
    let response = checked(response).await?;
    report(UploadProgress {
        acknowledged_bytes: size,
        total_bytes: size,
        resumed_bytes,
        phase: "complete",
    });
    Ok(Outcome {
        response: Some(response),
        resumed_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn untrusted_receipt_cannot_advance_or_switch_session() {
        let id = "a".repeat(64);
        let good = Progress {
            id: id.clone(),
            offset: 8,
            size_bytes: 10,
            completed: false,
        };
        assert!(good.valid(10, Some(&id), Some(8)));
        assert!(!good.valid(10, Some(&id), Some(9)));
        assert!(!good.valid(10, Some(&"b".repeat(64)), Some(8)));
        assert!(!Progress {
            id: "../../bad".into(),
            ..good
        }
        .valid(10, None, None));
    }
}
