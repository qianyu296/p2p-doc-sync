//! Small, shared SHA-256 wire-format helpers. No secret material or logging.
pub fn sha256_hex(digest: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(64);
    for byte in digest {
        // Writing into a String cannot fail.
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    sha256_hex(&Sha256::digest(bytes).into())
}

pub fn is_valid_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Hash exactly the size of a regular file from the verified open handle,
/// then rewind the same handle for upload. No path re-open. A size or mtime
/// change during hashing fails; a later content change is detected by the
/// server's independent streamed hash before committing.
pub async fn hash_open_file_and_rewind(
    file: &mut tokio::fs::File,
) -> anyhow::Result<(u64, String)> {
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
    file.seek(SeekFrom::Start(0)).await?;
    let initial = file.metadata().await?;
    if !initial.is_file() {
        anyhow::bail!("not a regular source file");
    }
    let size = initial.len();
    let modified = initial.modified().ok();
    let mut remaining = size;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut hash = Sha256::new();
    while remaining != 0 {
        let want = remaining.min(buffer.len() as u64) as usize;
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            file.read(&mut buffer[..want]),
        )
        .await??;
        if read == 0 {
            anyhow::bail!("source file ended during hashing");
        }
        hash.update(&buffer[..read]);
        remaining -= read as u64;
    }
    let after = file.metadata().await?;
    if after.len() != size || after.modified().ok() != modified {
        anyhow::bail!("source file changed during hashing");
    }
    file.seek(SeekFrom::Start(0)).await?;
    Ok((size, sha256_hex(&hash.finalize().into())))
}

/// Opaque snapshot validator for resumable reads. It binds path, size,
/// modification time and the actual filesystem identity where supported.
/// It is not a substitute for the final complete-content SHA-256.
pub fn file_snapshot_version(relative: &str, file: &std::fs::File) -> anyhow::Result<String> {
    use sha2::{Digest, Sha256};
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        anyhow::bail!("not a regular snapshot");
    }
    let mut hash = Sha256::new();
    hash.update(b"p2p-doc-sync/verified-archive-snapshot/v1");
    hash.update((relative.len() as u64).to_le_bytes());
    hash.update(relative.as_bytes());
    hash.update(metadata.len().to_le_bytes());
    let modified = metadata.modified()?;
    let since = match modified.duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    };
    hash.update(since.to_le_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash.update(metadata.dev().to_le_bytes());
        hash.update(metadata.ino().to_le_bytes());
        hash.update(metadata.ctime().to_le_bytes());
        hash.update(metadata.ctime_nsec().to_le_bytes());
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        hash.update(info.dwVolumeSerialNumber.to_le_bytes());
        hash.update(info.nFileIndexHigh.to_le_bytes());
        hash.update(info.nFileIndexLow.to_le_bytes());
    }
    Ok(sha256_hex(&hash.finalize().into()))
}
#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    #[tokio::test]
    async fn hash_rewinds_exact_open_file_handle() {
        use tokio::io::AsyncReadExt;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("fixture");
        std::fs::write(&path, b"abc").unwrap();
        let mut file = tokio::fs::File::open(&path).await.unwrap();
        let (size, digest) = hash_open_file_and_rewind(&mut file).await.unwrap();
        assert_eq!(size, 3);
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"abc");
    }

    #[test]
    fn snapshot_versions_are_stable_and_change_on_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("document");
        std::fs::write(&path, b"abc").unwrap();
        let old = std::fs::File::open(&path).unwrap();
        let original = file_snapshot_version("document", &old).unwrap();
        assert_eq!(original, file_snapshot_version("document", &old).unwrap());
        assert_ne!(original, file_snapshot_version("different", &old).unwrap());
        let staged = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        std::fs::write(staged.path(), b"xyz").unwrap();
        // Windows replacement of a currently open target may be denied.
        // This test concerns a successfully replaced version, not busy-file semantics.
        drop(old);
        staged.persist(&path).unwrap();
        let changed = std::fs::File::open(&path).unwrap();
        assert_ne!(
            original,
            file_snapshot_version("document", &changed).unwrap()
        );
    }

    #[test]
    fn canonical_sha256_hex() {
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256_hex(&Sha256::digest(b"abc").into()), expected);
        assert!(is_valid_sha256(expected));
        assert!(!is_valid_sha256(&expected.to_uppercase()));
        assert!(!is_valid_sha256("short"));
    }
}
