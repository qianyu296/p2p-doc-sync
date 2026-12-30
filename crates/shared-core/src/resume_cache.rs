//! Private Android P2P partial file state, independent of HTTP archive cache.
//! Call blocking filesystem operations from the blocking pool. A scope includes
//! the authenticated source node, credential and path; no token is serialized.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResumeManifest {
    schema: u8,
    pub version: String,
    pub size: u64,
}

impl ResumeManifest {
    pub fn new(version: String, size: u64) -> Result<Self> {
        if !crate::integrity::is_valid_sha256(&version) {
            bail!("invalid snapshot version");
        }
        Ok(Self {
            schema: 1,
            version,
            size,
        })
    }
    fn valid(&self) -> bool {
        self.schema == 1 && crate::integrity::is_valid_sha256(&self.version)
    }
}

pub(crate) struct ResumeCache {
    part: PathBuf,
    manifest: PathBuf,
    _lock: File,
}

fn scope_key(node: &str, token: &str, path: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"p2p-doc-sync/private-p2p-cache/v1");
    for value in [node, token, path] {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }
    crate::integrity::sha256_hex(&hash.finalize().into())
}

fn regular_file(path: &Path) -> Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Ok(false);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn private_open(path: &Path, create: bool, write: bool, exclusive: bool) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true)
        .write(write)
        .create(create && !exclusive)
        .create_new(exclusive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x00200000);
    }
    let f = opts.open(path)?;
    if !regular_file(path)? || !f.metadata()?.is_file() {
        bail!("invalid private resume file");
    }
    Ok(f)
}

impl ResumeCache {
    pub fn open(root: &Path, node: &str, token: &str, path: &str) -> Result<Self> {
        fs::create_dir_all(root)?;
        let root = fs::canonicalize(root)?;
        let key = scope_key(node, token, path);
        let lock = private_open(&root.join(format!("{key}.lock")), true, true, false)?;
        lock.try_lock()
            .map_err(|_| anyhow::anyhow!("file download already active"))?;
        Ok(Self {
            part: root.join(format!("{key}.part")),
            manifest: root.join(format!("{key}.json")),
            _lock: lock,
        })
    }

    pub fn clear(&self) -> Result<()> {
        for path in [&self.part, &self.manifest] {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// Actual persisted byte length determines the offset. Bad or missing
    /// metadata is never reused. A fully written body without trailer uses
    /// offset == total size to obtain only the authoritative digest.
    pub fn load(&self) -> Result<(u64, Option<ResumeManifest>)> {
        let read = || -> Result<(u64, ResumeManifest)> {
            if !regular_file(&self.part)? || !regular_file(&self.manifest)? {
                bail!("missing or invalid resume state");
            }
            let file = private_open(&self.manifest, false, false, false)?;
            let mut data = Vec::new();
            file.take(4097).read_to_end(&mut data)?;
            if data.len() > 4096 {
                bail!("oversize resume metadata");
            }
            let m: ResumeManifest = serde_json::from_slice(&data)?;
            let offset = private_open(&self.part, false, false, false)?
                .metadata()?
                .len();
            if !m.valid() || offset > m.size {
                bail!("invalid resume state");
            }
            Ok((offset, m))
        };
        match read() {
            Ok((offset, m)) => Ok((offset, Some(m))),
            Err(_) => {
                self.clear()?;
                Ok((0, None))
            }
        }
    }

    pub fn prepare(&self, manifest: &ResumeManifest, offset: u64) -> Result<File> {
        if offset == 0 {
            self.clear()?;
            let mut stage = tempfile::NamedTempFile::new_in(
                self.manifest.parent().context("cache parent missing")?,
            )?;
            serde_json::to_writer(stage.as_file_mut(), manifest)?;
            stage.as_file_mut().flush()?;
            stage.as_file().sync_all()?;
            stage.persist(&self.manifest).map_err(|e| e.error)?;
            private_open(&self.part, true, true, true)
        } else {
            let (actual, previous) = self.load()?;
            if actual != offset || previous.as_ref() != Some(manifest) {
                bail!("partial cache changed");
            }
            let file = private_open(&self.part, false, true, false)?;
            if file.metadata()?.len() != offset {
                bail!("partial length changed");
            }
            Ok(file)
        }
    }

    pub fn publish(self, destination: &Path) -> Result<()> {
        // Same-filesystem rename is atomic; on failure leave the verified
        // partial for retry and never overwrite with incomplete content.
        fs::rename(&self.part, destination)?;
        let _ = fs::remove_file(&self.manifest);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn durable_cache_scopes_by_node_token_path_and_locks() {
        let dir = tempfile::tempdir().unwrap();
        let m = ResumeManifest::new("a".repeat(64), 6).unwrap();
        let cache = ResumeCache::open(dir.path(), "node", "token", "folder/a").unwrap();
        let mut f = cache.prepare(&m, 0).unwrap();
        f.write_all(b"abc").unwrap();
        f.sync_all().unwrap();
        drop(f);
        assert!(ResumeCache::open(dir.path(), "node", "token", "folder/a").is_err());
        drop(cache);
        let cache = ResumeCache::open(dir.path(), "node", "token", "folder/a").unwrap();
        assert_eq!(cache.load().unwrap(), (3, Some(m.clone())));
        for (node, token, path) in [
            ("other", "token", "folder/a"),
            ("node", "other", "folder/a"),
            ("node", "token", "folder/b"),
        ] {
            assert_eq!(
                ResumeCache::open(dir.path(), node, token, path)
                    .unwrap()
                    .load()
                    .unwrap(),
                (0, None)
            );
        }
        let changed = ResumeManifest::new("b".repeat(64), 6).unwrap();
        assert!(cache.prepare(&changed, 3).is_err());
        assert_eq!(cache.load().unwrap().0, 3);
        cache.clear().unwrap();
        assert_eq!(cache.load().unwrap(), (0, None));
    }
    #[test]
    fn malformed_cache_is_discarded_not_published() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ResumeCache::open(dir.path(), "node", "token", "a").unwrap();
        let m = ResumeManifest::new("1".repeat(64), 3).unwrap();
        let mut f = cache.prepare(&m, 0).unwrap();
        f.write_all(b"oversized").unwrap();
        drop(f);
        assert_eq!(cache.load().unwrap(), (0, None));
        assert!(!cache.part.exists());
        let f = cache.prepare(&m, 0).unwrap();
        drop(f);
        fs::write(&cache.manifest, b"invalid").unwrap();
        assert_eq!(cache.load().unwrap(), (0, None));
    }
}
