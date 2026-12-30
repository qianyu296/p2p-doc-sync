//! Desktop resumable upload transport. Journal completion remains the caller's
//! responsibility and is only possible after a successful final commit.
use serde::Deserialize;
use shared_core::integrity::{is_valid_sha256, sha256_bytes};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const CHUNK_BYTES: usize = 4 * 1024 * 1024;
// Start and finish may hash up to the entire archive quota and preserve a
// previous version. A generous finite HTTP budget is distinct from the
// quicker TCP keepalive dead-connection detection in archive_upload_client.
const VERIFY_REQUEST_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const CHUNK_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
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

fn receipt_error(error: reqwest::Error) -> UploadTransferError {
    if error.is_timeout() || error.is_connect() || error.is_body() {
        UploadTransferError::Network
    } else {
        UploadTransferError::Protocol
    }
}

async fn checked(response: reqwest::Response) -> Result<reqwest::Response, UploadTransferError> {
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(UploadTransferError::Http(response.status().as_u16()))
    }
}

fn start_body(
    path: &str,
    size: u64,
    digest: &str,
    base_sha256: Option<&str>,
    expected_base_version: Option<&str>,
    expected_base_absent: bool,
) -> Result<serde_json::Value, UploadTransferError> {
    // Explicit absent and present expectations are mutually exclusive. Never
    // infer an admin confirmation solely from a missing journal baseline.
    if expected_base_absent && (base_sha256.is_some() || expected_base_version.is_some()) {
        return Err(UploadTransferError::Protocol);
    }
    let mut body = serde_json::json!({"path":path,"size_bytes":size,"sha256":digest,"guarded":true,"base_sha256":base_sha256});
    if let Some(version) = expected_base_version {
        body["expected_base_version"] = serde_json::Value::String(version.into());
    }
    if expected_base_absent {
        body["expected_base_absent"] = serde_json::Value::Bool(true);
    }
    Ok(body)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn upload(
    client: &reqwest::Client,
    chunk_client: &reqwest::Client,
    base: &str,
    token: &str,
    file: &mut tokio::fs::File,
    path: &str,
    size: u64,
    digest: &str,
    base_sha256: Option<&str>,
    expected_base_version: Option<&str>,
    expected_base_absent: bool,
    mut report: impl FnMut(UploadProgress) + Send,
) -> Result<Outcome, UploadTransferError> {
    let root = format!("{}/api/files/upload-resume", base.trim_end_matches('/'));
    let body = start_body(
        path, size, digest, base_sha256, expected_base_version, expected_base_absent,
    )?;
    report(UploadProgress {
        acknowledged_bytes: 0,
        total_bytes: size,
        resumed_bytes: 0,
        phase: "starting",
    });
    let start = client
        .post(format!("{root}/start"))
        .bearer_auth(token)
        .json(&body)
        .timeout(VERIFY_REQUEST_TIMEOUT)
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
        .map_err(receipt_error)?;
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
    while offset < size {
        let count = (size - offset).min(CHUNK_BYTES as u64) as usize;
        // The request owns this chunk until send completes, so read directly
        // into its exact-size allocation instead of copying a 4 MiB buffer.
        let mut bytes = vec![0u8; count];
        file.read_exact(&mut bytes)
            .await
            .map_err(|_| UploadTransferError::SourceChanged)?;
        let block_digest = sha256_bytes(&bytes);
        let response = chunk_client
            .post(format!("{root}/chunk/{id}"))
            .bearer_auth(token)
            .query(&[("offset", offset)])
            .header("Content-Length", count)
            .header("X-P2P-SHA256", block_digest)
            .body(bytes)
            .timeout(CHUNK_REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|_| UploadTransferError::Network)?;
        let next = checked(response)
            .await?
            .json::<Progress>()
            .await
            .map_err(receipt_error)?;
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
        .timeout(VERIFY_REQUEST_TIMEOUT)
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
    fn admin_absent_confirmation_is_never_inferred_from_an_empty_baseline() {
        let digest = "a".repeat(64);
        let version = "b".repeat(64);
        let baseline = "c".repeat(64);
        let ordinary = start_body("doc.txt", 10, &digest, None, None, false).unwrap();
        assert_eq!(ordinary["base_sha256"], serde_json::Value::Null);
        assert!(ordinary.get("expected_base_absent").is_none());
        assert!(ordinary.get("expected_base_version").is_none());
        let absent = start_body("doc.txt", 10, &digest, None, None, true).unwrap();
        assert_eq!(absent["expected_base_absent"], true);
        assert!(absent.get("expected_base_version").is_none());
        let existing = start_body("doc.txt", 10, &digest, Some(&baseline), Some(&version), false).unwrap();
        assert_eq!(existing["expected_base_version"], version.as_str());
        assert!(existing.get("expected_base_absent").is_none());
        assert!(start_body("doc.txt", 10, &digest, Some(&baseline), Some(&version), true).is_err());
    }

    #[tokio::test]
    async fn stalled_start_response_is_network_failure_without_acknowledgement() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 2048];
            let _ = socket.read(&mut request).await.unwrap();
            // Partial HTTP response holds the connection open without a
            // complete receipt; it must not be acknowledged as committed.
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{").await.unwrap();
            tokio::time::sleep(Duration::from_secs(3)).await;
        });
        let source = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(source.path(), b"x").unwrap();
        let mut file = tokio::fs::File::open(source.path()).await.unwrap();
        let client = reqwest::Client::builder()
            .read_timeout(Duration::from_millis(250))
            .redirect(reqwest::redirect::Policy::none())
            .build().unwrap();
        let mut events = Vec::new();
        let result = tokio::time::timeout(Duration::from_secs(2), upload(
            &client, &client, &url, "fixture", &mut file, "demo.txt", 1,
            &sha256_bytes(b"x"), None, None, false, |event| events.push(event),
        )).await.expect("bounded read timeout");
        assert!(matches!(result, Err(UploadTransferError::Network)));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].phase, "starting");
        assert_eq!(events[0].acknowledged_bytes, 0);
        server.abort();
    }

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

