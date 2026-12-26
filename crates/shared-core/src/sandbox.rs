use std::path::{Component, Path, PathBuf};
use thiserror::Error;

/// Fixed subdirectory name inside the shared root for mobile LAN uploads.
pub const MOBILE_UPLOAD_DIR: &str = "MobileUploads";

#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("shared root does not exist or is not a directory: {0}")]
    InvalidRoot(PathBuf),
    #[error("path escapes shared directory boundary: {0}")]
    PathEscape(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Enforces strict directory isolation so only files inside configured shared roots
/// can be read, listed, or written.
#[derive(Debug, Clone)]
pub struct SharedSandbox {
    root: PathBuf,
}

impl SharedSandbox {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, SandboxError> {
        let canonical = std::fs::canonicalize(root.as_ref())
            .map_err(|_| SandboxError::InvalidRoot(root.as_ref().to_path_buf()))?;
        if !canonical.is_dir() {
            return Err(SandboxError::InvalidRoot(canonical));
        }
        Ok(Self { root: canonical })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolves a relative path safely inside the shared root, rejecting `..`,
    /// root prefixes, and symlink escapes.
    pub fn resolve_read(&self, relative: &str) -> Result<PathBuf, SandboxError> {
        let joined = self.join_relative(relative)?;
        let canonical = std::fs::canonicalize(&joined)?;
        if !canonical.starts_with(&self.root) {
            return Err(SandboxError::PathEscape(relative.to_string()));
        }
        Ok(canonical)
    }

    /// Resolves a relative path safely inside the shared root for writing (creating
    /// missing parent directories inside the boundary), rejecting `..`, root
    /// prefixes, and symlink escapes.
    pub fn resolve_write(&self, relative: &str) -> Result<PathBuf, SandboxError> {
        let joined = self.join_relative(relative)?;
        if joined == self.root {
            return Err(SandboxError::PathEscape(relative.to_string()));
        }
        let Some(parent) = joined.parent() else {
            return Err(SandboxError::PathEscape(relative.to_string()));
        };
        let Some(file_name) = joined.file_name() else {
            return Err(SandboxError::PathEscape(relative.to_string()));
        };
        std::fs::create_dir_all(parent)?;
        let canonical_parent = std::fs::canonicalize(parent)?;
        if !canonical_parent.starts_with(&self.root) {
            return Err(SandboxError::PathEscape(relative.to_string()));
        }
        Ok(canonical_parent.join(file_name))
    }

    /// Resolves a destination path inside the fixed `MobileUploads/` subdirectory
    /// for incoming mobile LAN uploads.
    pub fn resolve_mobile_upload(&self, filename: &str) -> Result<PathBuf, SandboxError> {
        let file_only = Path::new(filename)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .ok_or_else(|| SandboxError::PathEscape(filename.to_string()))?;

        let upload_dir = self.root.join(MOBILE_UPLOAD_DIR);
        std::fs::create_dir_all(&upload_dir)?;

        let canonical_dir = std::fs::canonicalize(&upload_dir)?;
        if !canonical_dir.starts_with(&self.root) {
            return Err(SandboxError::PathEscape(filename.to_string()));
        }
        Ok(canonical_dir.join(file_only))
    }

    fn join_relative(&self, relative: &str) -> Result<PathBuf, SandboxError> {
        let rel_path = Path::new(relative);
        let mut target = self.root.clone();
        for comp in rel_path.components() {
            match comp {
                Component::Normal(part) => target.push(part),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(SandboxError::PathEscape(relative.to_string()));
                }
            }
        }
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_test_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("p2p_sandbox_{name}_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sandbox_allows_inside_and_blocks_escape() {
        let root = temp_test_dir("escape");
        let file = root.join("doc.txt");
        std::fs::write(&file, b"hello").unwrap();

        let sb = SharedSandbox::new(&root).unwrap();
        assert!(sb.resolve_read("doc.txt").is_ok());
        assert!(matches!(
            sb.resolve_read("../secret.txt"),
            Err(SandboxError::PathEscape(_))
        ));
        assert!(matches!(
            sb.resolve_read("/etc/passwd"),
            Err(SandboxError::PathEscape(_))
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mobile_upload_forces_fixed_subdirectory() {
        let root = temp_test_dir("mobile_upload");
        let sb = SharedSandbox::new(&root).unwrap();
        let dest = sb.resolve_mobile_upload("../../evil/note.pdf").unwrap();
        assert_eq!(dest.file_name().unwrap(), "note.pdf");
        assert_eq!(
            dest.parent().unwrap().file_name().unwrap(),
            MOBILE_UPLOAD_DIR
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
