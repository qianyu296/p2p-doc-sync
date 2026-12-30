//! Current-user Windows DPAPI key storage. No plaintext fallback.
use anyhow::{anyhow, bail, Context, Result};
use rand::{rngs::OsRng, RngCore};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    },
};

const MAX_BLOB: u64 = 16 * 1024;

pub fn identity_directory() -> Result<PathBuf> {
    let root = std::env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow!("APPDATA unavailable; identity initialization disabled"))?;
    Ok(PathBuf::from(root).join("p2p-doc-sync"))
}

pub fn load_or_create_identity() -> Result<[u8; 32]> {
    load_or_create_at(&identity_directory()?)
}

fn load_or_create_at(dir: &Path) -> Result<[u8; 32]> {
    fs::create_dir_all(dir)?;
    let path = dir.join("identity.dpapi");
    let marker = dir.join("identity.initialized");
    let key = match open_identity(&path) {
        Ok(key) => key,
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            match fs::metadata(&marker) {
                Ok(_) => bail!("Saved device identity is missing; explicit re-pairing is required"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            let mut key = [0_u8; 32];
            OsRng
                .try_fill_bytes(&mut key)
                .map_err(|_| anyhow!("OS random source unavailable"))?;
            let encrypted = protect(&key)?;
            let mut stage = tempfile::NamedTempFile::new_in(dir)?;
            stage.write_all(&encrypted)?;
            stage.as_file().sync_all()?;
            match stage.persist_noclobber(&path) {
                Ok(_) => key,
                // Another instance initialized the same identity. Never replace
                // it or start a node on an uncommitted key.
                Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                    open_identity(&path)?
                }
                Err(e) => return Err(e.error.into()),
            }
        }
        Err(error) => return Err(error),
    };
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
    {
        Ok(file) => file.sync_all()?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    Ok(key)
}

fn open_identity(path: &Path) -> Result<[u8; 32]> {
    let file = File::open(path)?;
    if !file.metadata()?.is_file() || file.metadata()?.len() > MAX_BLOB {
        bail!("Protected identity has invalid size or type");
    }
    let mut encrypted = Vec::new();
    file.take(MAX_BLOB + 1).read_to_end(&mut encrypted)?;
    if encrypted.is_empty() || encrypted.len() as u64 > MAX_BLOB {
        bail!("Protected identity has invalid size");
    }
    unprotect(&encrypted)
}

// DPAPI allocates the output; always free it with LocalFree. Do not print
// payload, input key, or platform-provided sensitive detail in error messages.
struct BlobOutput(CRYPT_INTEGER_BLOB);
impl BlobOutput {
    fn new() -> Self {
        Self(CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        })
    }
    fn bytes(&self) -> Result<&[u8]> {
        if self.0.pbData.is_null() || self.0.cbData == 0 {
            bail!("DPAPI returned no data");
        }
        // SAFETY: successful DPAPI owns a buffer of exactly cbData bytes.
        Ok(unsafe { std::slice::from_raw_parts(self.0.pbData, self.0.cbData as usize) })
    }
}
impl Drop for BlobOutput {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            // SAFETY: the allocation came from DPAPI and has not been freed.
            unsafe {
                let _ = LocalFree(self.0.pbData.cast());
            }
        }
    }
}

fn protect(key: &[u8; 32]) -> Result<Vec<u8>> {
    protect_bytes(key)
}

/// Current-user DPAPI for other small typed credentials as well as identity.
pub(crate) fn protect_bytes(plaintext: &[u8]) -> Result<Vec<u8>> {
    if plaintext.is_empty() || plaintext.len() > 4096 {
        bail!("invalid protected payload size");
    }
    let mut input = plaintext.to_vec();
    let blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input.len())?,
        pbData: input.as_mut_ptr(),
    };
    let mut output = BlobOutput::new();
    // SAFETY: input lives throughout the call; DPAPI writes output. No machine
    // scope flag is set: the current Windows user owns the encryption.
    let ok = unsafe {
        CryptProtectData(
            &blob,
            null(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output.0,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error()).context("DPAPI protection failed");
    }
    Ok(output.bytes()?.to_vec())
}

fn unprotect(encrypted: &[u8]) -> Result<[u8; 32]> {
    unprotect_bytes(encrypted)?
        .try_into()
        .map_err(|_| anyhow!("Protected identity is malformed"))
}

pub(crate) fn unprotect_bytes(encrypted: &[u8]) -> Result<Vec<u8>> {
    if encrypted.is_empty() || encrypted.len() as u64 > MAX_BLOB {
        bail!("invalid protected blob size");
    }
    let mut input = encrypted.to_vec();
    let blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input.len())?,
        pbData: input.as_mut_ptr(),
    };
    let mut output = BlobOutput::new();
    // SAFETY: DPAPI allocates output, and BlobOutput releases the allocation.
    let ok = unsafe {
        CryptUnprotectData(
            &blob,
            null_mut(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output.0,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error()).context("DPAPI unprotect failed");
    }
    let bytes = output.bytes()?;
    if bytes.len() > 4096 {
        bail!("invalid protected payload size");
    }
    Ok(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn key_is_stable_encrypted_and_missing_key_fails_closed() {
        let temp = tempfile::tempdir().unwrap();
        let first = load_or_create_at(temp.path()).unwrap();
        assert_eq!(first, load_or_create_at(temp.path()).unwrap());
        let stored = fs::read(temp.path().join("identity.dpapi")).unwrap();
        assert!(!stored.windows(32).any(|window| window == first));
        fs::remove_file(temp.path().join("identity.dpapi")).unwrap();
        assert!(load_or_create_at(temp.path()).is_err());
    }
    #[test]
    fn malformed_identity_is_not_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("identity.dpapi");
        fs::write(&path, b"corrupt").unwrap();
        assert!(load_or_create_at(temp.path()).is_err());
        assert_eq!(fs::read(path).unwrap(), b"corrupt");
    }
}
