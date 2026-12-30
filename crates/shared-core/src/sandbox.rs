use std::fs::{self, File, Metadata};
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Fixed subdirectory name inside the shared root for mobile LAN uploads.
pub const MOBILE_UPLOAD_DIR: &str = "MobileUploads";
pub const STAGE_PREFIX: &str = ".p2p-stage-";
const ARCHIVE_INSTANCE_NAME: &str = ".p2p-stage-instance.lock";

/// The archive service must hold this advisory lock for its entire lifetime.
/// Keeping the file inside the reserved, unaddressable namespace ties it to
/// the actual archive root even if a second service specifies another state dir.
pub struct ArchiveInstanceLock {
    root: PathBuf,
    _file: File,
}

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
    #[cfg(unix)]
    root_handle: std::sync::Arc<File>,
}

impl SharedSandbox {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, SandboxError> {
        let canonical = std::fs::canonicalize(root.as_ref())
            .map_err(|_| SandboxError::InvalidRoot(root.as_ref().to_path_buf()))?;
        if !canonical.is_dir() {
            return Err(SandboxError::InvalidRoot(canonical));
        }
        #[cfg(unix)]
        let root_handle = {
            use rustix::fs::{open, Mode, OFlags};
            let fd = open(
                &canonical,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(std::io::Error::from)?;
            std::sync::Arc::new(File::from(fd))
        };
        Ok(Self {
            root: canonical,
            #[cfg(unix)]
            root_handle,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// All path segments must be portable, literal names. This rejects Windows
    /// ADS, reserved DOS device names, alternate separators, trailing-dot/space
    /// aliases, and our private upload staging namespace on every platform.
    fn verify_root(&self) -> Result<(), SandboxError> {
        let meta = fs::symlink_metadata(&self.root)?;
        if is_redirected(&meta) || !meta.is_dir() || fs::canonicalize(&self.root)? != self.root {
            return Err(SandboxError::InvalidRoot(self.root.clone()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let original = self.root_handle.metadata()?;
            if original.dev() != meta.dev() || original.ino() != meta.ino() {
                return Err(SandboxError::InvalidRoot(self.root.clone()));
            }
        }
        Ok(())
    }

    fn segments<'a>(&self, relative: &'a str) -> Result<Vec<&'a str>, SandboxError> {
        let parts: Vec<_> = relative.split('/').collect();
        if parts.len() > 128
            || relative.len() > 4096
            || parts.iter().any(|part| !safe_segment(part))
        {
            return Err(SandboxError::PathEscape(relative.to_string()));
        }
        Ok(parts)
    }

    pub fn resolve_read(&self, relative: &str) -> Result<PathBuf, SandboxError> {
        self.verify_root()?;
        let parts = self.segments(relative)?;
        let mut path = self.root.clone();
        for (index, part) in parts.iter().enumerate() {
            path.push(part);
            let metadata = fs::symlink_metadata(&path)?;
            if is_redirected(&metadata) || (index + 1 < parts.len() && !metadata.is_dir()) {
                return Err(SandboxError::PathEscape(relative.to_string()));
            }
            if !metadata.is_dir() && !is_regular_file(&metadata) {
                return Err(SandboxError::PathEscape(relative.to_string()));
            }
        }
        if fs::canonicalize(&path)? != path {
            return Err(SandboxError::PathEscape(relative.to_string()));
        }
        Ok(path)
    }

    /// Validate each existing ancestor before creating anything. Unlike
    /// create_dir_all on an unchecked path, a symlink cannot create outside
    /// directories before the subsequent boundary check.
    pub fn resolve_write(&self, relative: &str) -> Result<PathBuf, SandboxError> {
        self.verify_root()?;
        let parts = self.segments(relative)?;
        let mut path = self.root.clone();
        for (index, part) in parts.iter().enumerate() {
            path.push(part);
            let last = index + 1 == parts.len();
            match fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    if is_redirected(&metadata)
                        || (last && !is_regular_file(&metadata))
                        || (!last && !metadata.is_dir())
                        || fs::canonicalize(&path)? != path
                    {
                        return Err(SandboxError::PathEscape(relative.to_string()));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if !last {
                        match fs::create_dir(&path) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                            Err(e) => return Err(e.into()),
                        }
                        let metadata = fs::symlink_metadata(&path)?;
                        if is_redirected(&metadata)
                            || !metadata.is_dir()
                            || fs::canonicalize(&path)? != path
                        {
                            return Err(SandboxError::PathEscape(relative.to_string()));
                        }
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(path)
    }

    /// Open with no-follow semantics and confirm the actual handle is a regular
    /// file. On Unix, each component is opened relative to a directory FD.
    pub fn open_read(&self, relative: &str) -> Result<File, SandboxError> {
        let path = self.resolve_read(relative)?;
        #[cfg(unix)]
        let file: File = {
            use rustix::fs::{openat, Mode, OFlags};
            let parts = self.segments(relative)?;
            let mut current = self.root_handle.try_clone()?;
            for (index, part) in parts.iter().enumerate() {
                let mut flags =
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
                if index + 1 != parts.len() {
                    flags |= OFlags::DIRECTORY;
                }
                current = openat(&current, *part, flags, Mode::empty())
                    .map_err(std::io::Error::from)?
                    .into();
            }
            current
        };
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_FLAG_OPEN_REPARSE_POINT: the last component itself is opened.
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(0x00200000)
                .open(&path)?
        };
        #[cfg(not(any(unix, windows)))]
        let file = File::open(&path)?;
        #[cfg(windows)]
        {
            use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
            use windows_sys::Win32::Storage::FileSystem::{
                GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
            };
            let handle = file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0
                || info.nNumberOfLinks != 1
            {
                return Err(SandboxError::PathEscape(relative.to_string()));
            }
            let mut buffer = vec![0u16; 32768];
            let length = unsafe {
                GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), buffer.len() as u32, 0)
            } as usize;
            if length == 0
                || length >= buffer.len()
                || PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length])) != path
            {
                return Err(SandboxError::PathEscape(relative.to_string()));
            }
        }
        if !is_regular_file(&file.metadata()?) || self.resolve_read(relative)? != path {
            return Err(SandboxError::PathEscape(relative.to_string()));
        }
        Ok(file)
    }

    /// Mobile legacy destination remains restricted to the fixed directory.
    pub fn resolve_mobile_upload(&self, filename: &str) -> Result<PathBuf, SandboxError> {
        let file_only = filename.rsplit('/').next().unwrap_or("");
        self.resolve_write(&format!("{MOBILE_UPLOAD_DIR}/{file_only}"))
    }

    pub fn acquire_archive_instance(&self) -> Result<ArchiveInstanceLock, SandboxError> {
        self.verify_root()?;
        let path = self.root.join(ARCHIVE_INSTANCE_NAME);
        match fs::symlink_metadata(&path) {
            Ok(meta) if !is_regular_file(&meta) => {
                return Err(SandboxError::PathEscape(ARCHIVE_INSTANCE_NAME.into()))
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x00200000);
        }
        let file = options.open(&path)?;
        if !internal_handle_matches(&file, &path)? {
            return Err(SandboxError::PathEscape(ARCHIVE_INSTANCE_NAME.into()));
        }
        file.try_lock()
            .map_err(|_| std::io::Error::other("archive root already active in another service"))?;
        Ok(ArchiveInstanceLock {
            root: self.root.clone(),
            _file: file,
        })
    }

    /// Remove only abandoned tempfile-style staging names; never delete a
    /// directory, symbolic link, reparse point, hardlink, or arbitrary file.
    /// Call on startup before accepting requests while the instance lock is held.
    pub fn reap_archive_stages(&self, lock: &ArchiveInstanceLock) -> Result<usize, SandboxError> {
        self.verify_root()?;
        if lock.root != self.root {
            return Err(SandboxError::InvalidRoot(self.root.clone()));
        }
        let mut stack = vec![self.root.clone()];
        let mut removed = 0usize;
        let mut seen = 0usize;
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                seen += 1;
                if seen > 100_000 {
                    return Err(std::io::Error::other("archive recovery entry cap reached").into());
                }
                let path = entry.path();
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let meta = fs::symlink_metadata(&path)?;
                if is_redirected(&meta) {
                    continue;
                }
                if meta.is_dir() && safe_segment(&name) {
                    let relative = path
                        .strip_prefix(&self.root)
                        .map_err(|_| SandboxError::PathEscape(name.clone()))?
                        .to_string_lossy()
                        .replace('\\', "/");
                    if self.resolve_read(&relative).is_ok() {
                        stack.push(path);
                    }
                } else if is_regular_file(&meta)
                    && name.strip_prefix(STAGE_PREFIX).is_some_and(|suffix| {
                        (suffix.len() == 6 || suffix.len() == 12)
                            && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
                    })
                {
                    let mut opts = fs::OpenOptions::new();
                    opts.read(true);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::OpenOptionsExt;
                        opts.custom_flags(
                            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits()
                                as i32,
                        );
                    }
                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::OpenOptionsExt;
                        opts.custom_flags(0x00200000);
                    }
                    let file = opts.open(&path)?;
                    if !internal_handle_matches(&file, &path)? {
                        continue;
                    }
                    drop(file); // Windows does not permit replacement/removal while open.
                    if !is_regular_file(&fs::symlink_metadata(&path)?) {
                        continue;
                    }
                    fs::remove_file(&path)?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    /// A bounded directory walk that never deliberately traverses redirects or
    /// publishes special files, nonportable aliases or private staging names.
    pub fn walk_files(&self, max_entries: usize) -> Result<Vec<PathBuf>, SandboxError> {
        Ok(self
            .walk_metadata_impl(max_entries, false, false)?
            .into_iter()
            .map(|(path, _)| path)
            .collect())
    }

    /// List metadata from the same validated file handle. Windows already
    /// needs this open to verify hardlink count and final path.
    pub fn walk_file_metadata(
        &self,
        max_entries: usize,
    ) -> Result<Vec<(PathBuf, Metadata)>, SandboxError> {
        self.walk_metadata_impl(max_entries, true, false)
    }

    /// Desktop shares intentionally omit hidden/temporary files and hidden
    /// subtrees. Explicit archive uploads keep their existing API behavior.
    pub fn walk_desktop_files(&self, max_entries: usize) -> Result<Vec<PathBuf>, SandboxError> {
        Ok(self
            .walk_metadata_impl(max_entries, false, true)?
            .into_iter()
            .map(|(p, _)| p)
            .collect())
    }
    pub fn walk_desktop_metadata(
        &self,
        max_entries: usize,
    ) -> Result<Vec<(PathBuf, Metadata)>, SandboxError> {
        self.walk_metadata_impl(max_entries, true, true)
    }

    fn walk_metadata_impl(
        &self,
        max_entries: usize,
        verify_handles: bool,
        desktop_only: bool,
    ) -> Result<Vec<(PathBuf, Metadata)>, SandboxError> {
        self.verify_root()?;
        let mut files = Vec::new();
        let mut stack = vec![self.root.clone()];
        let mut seen = 0;
        while let Some(dir) = stack.pop() {
            let children = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(error) if dir != self.root && error.kind() == std::io::ErrorKind::NotFound => {
                    continue
                }
                Err(error) => return Err(error.into()),
            };
            for entry in children {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error.into()),
                };
                seen += 1;
                if seen > max_entries {
                    return Err(std::io::Error::other("directory entry limit reached").into());
                }
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !safe_segment(&name) || (desktop_only && !desktop_share_eligible(&name)) {
                    continue;
                }
                let path = entry.path();
                let relative = path
                    .strip_prefix(&self.root)
                    .map_err(|_| SandboxError::PathEscape(name))?
                    .to_string_lossy()
                    .replace('\\', "/");
                let metadata = match fs::symlink_metadata(&path) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error.into()),
                };
                if is_redirected(&metadata) {
                    continue;
                }
                if metadata.is_dir() {
                    match self.resolve_read(&relative) {
                        Ok(_) => stack.push(path),
                        Err(SandboxError::PathEscape(_)) => continue,
                        Err(SandboxError::Io(error))
                            if error.kind() == std::io::ErrorKind::NotFound =>
                        {
                            continue
                        }
                        Err(error) => return Err(error),
                    }
                } else if is_regular_file(&metadata) {
                    let checked = if verify_handles || cfg!(windows) {
                        match self
                            .open_read(&relative)
                            .and_then(|file| Ok(file.metadata()?))
                        {
                            Ok(metadata) => metadata,
                            Err(SandboxError::PathEscape(_)) => continue,
                            Err(SandboxError::Io(error))
                                if error.kind() == std::io::ErrorKind::NotFound =>
                            {
                                continue
                            }
                            Err(error) => return Err(error),
                        }
                    } else {
                        match self.resolve_read(&relative) {
                            Ok(_) => metadata,
                            Err(SandboxError::PathEscape(_)) => continue,
                            Err(SandboxError::Io(error))
                                if error.kind() == std::io::ErrorKind::NotFound =>
                            {
                                continue
                            }
                            Err(error) => return Err(error),
                        }
                    };
                    files.push((path, checked));
                }
            }
        }
        Ok(files)
    }
}

/// Privacy-oriented PC automatic sharing policy. The caller must still
/// validate the relative path using SharedSandbox; this is a visibility filter,
/// not an authorization or sandbox replacement.
pub fn desktop_share_eligible(relative: &str) -> bool {
    relative.split('/').all(|component| {
        let lower = component.to_ascii_lowercase();
        !component.is_empty()
            && !component.starts_with('.')
            && !component.starts_with("~$")
            && !lower.ends_with(".tmp")
            && !lower.ends_with(".uploading")
    })
}

fn safe_segment(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > 255
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|c| c.is_control() || "\\:<>\"|?*".contains(c))
        || name.to_ascii_lowercase().starts_with(STAGE_PREFIX)
    {
        return false;
    }
    let base = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    if let Some(suffix) = base
        .strip_prefix("COM")
        .or_else(|| base.strip_prefix("LPT"))
    {
        if matches!(
            suffix,
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        ) {
            return false;
        }
    }
    true
}

fn is_redirected(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn internal_handle_matches(file: &File, path: &Path) -> Result<bool, SandboxError> {
    if !is_regular_file(&file.metadata()?)
        || !is_regular_file(&fs::symlink_metadata(path)?)
        || fs::canonicalize(path)? != path
    {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata()?;
        let named = fs::symlink_metadata(path)?;
        Ok(opened.dev() == named.dev() && opened.ino() == named.ino())
    }
    #[cfg(windows)]
    {
        use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
        };
        let handle = file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 || info.nNumberOfLinks != 1
        {
            return Ok(false);
        }
        let mut buffer = vec![0u16; 32768];
        let length = unsafe {
            GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), buffer.len() as u32, 0)
        } as usize;
        Ok(length != 0
            && length < buffer.len()
            && PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length])) == path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        Ok(true)
    }
}

fn is_regular_file(meta: &Metadata) -> bool {
    if !meta.is_file() || is_redirected(meta) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() > 1 {
            return false;
        }
    }
    true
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
    fn portable_aliases_and_internal_staging_are_forbidden() {
        let temp = tempfile::tempdir().unwrap();
        let sb = SharedSandbox::new(temp.path()).unwrap();
        for path in [
            "",
            ".",
            "a//b",
            "a/../b",
            "a/./b",
            "a\\b",
            "C:secret",
            "name:stream",
            "NUL.txt",
            "COM1.log",
            "LPT².txt",
            "ends.",
            "ends ",
            ".P2P-STAGE-secret",
        ] {
            assert!(sb.resolve_write(path).is_err(), "{path}");
        }
        let path = sb.resolve_write("文档/会议记录.txt").unwrap();
        fs::write(&path, b"fixture").unwrap();
        assert!(sb.open_read("文档/会议记录.txt").is_ok());
        assert_eq!(sb.walk_files(10).unwrap(), vec![path]);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_rejected_before_creation_read_listing_and_overwrite() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("archive");
        let outside = temp.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"outside").unwrap();
        fs::write(root.join("inside.txt"), b"inside").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("jump")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("filelink")).unwrap();
        std::os::unix::fs::symlink(root.join("inside.txt"), root.join("alias")).unwrap();
        fs::hard_link(outside.join("secret.txt"), root.join("hardlink")).unwrap();
        fs::write(root.join(".p2p-stage-leftover"), b"partial").unwrap();
        let sb = SharedSandbox::new(&root).unwrap();
        for bad in [
            "jump/secret.txt",
            "filelink",
            "alias",
            "hardlink",
            ".p2p-stage-leftover",
        ] {
            assert!(sb.open_read(bad).is_err(), "{bad}");
            assert!(sb.resolve_write(bad).is_err(), "{bad}");
        }
        assert!(sb.resolve_write("jump/created/bad.txt").is_err());
        assert!(!outside.join("created").exists());
        assert_eq!(sb.walk_files(100).unwrap(), vec![root.join("inside.txt")]);
        assert_eq!(fs::read(outside.join("secret.txt")).unwrap(), b"outside");
    }

    #[cfg(windows)]
    #[test]
    fn windows_junction_and_hardlink_do_not_escape() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("archive");
        let outside = temp.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("outside.txt"), b"secret").unwrap();
        fs::write(root.join("inside.txt"), b"inside").unwrap();
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(root.join("junction"))
            .arg(&outside)
            .status()
            .unwrap();
        assert!(status.success());
        fs::hard_link(outside.join("outside.txt"), root.join("hardlink.txt")).unwrap();
        let sb = SharedSandbox::new(&root).unwrap();
        assert!(sb.open_read("inside.txt").is_ok());
        assert!(sb.open_read("junction/outside.txt").is_err());
        assert!(sb.resolve_write("junction/new/file.txt").is_err());
        assert!(sb.open_read("hardlink.txt").is_err());
        assert!(!outside.join("new").exists());
        fs::remove_dir(root.join("junction")).unwrap();
    }

    #[test]
    fn desktop_filter_keeps_hidden_subtrees_and_temporary_files_out_without_deletion() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join(".hidden")).unwrap();
        fs::write(root.path().join(".hidden/secret.txt"), b"hidden").unwrap();
        for name in [
            ".env",
            "~$office.docx",
            "note.TMP",
            "upload.uploading",
            "visible.txt",
        ] {
            fs::write(root.path().join(name), b"fixture").unwrap();
        }
        let sb = SharedSandbox::new(root.path()).unwrap();
        let files = sb.walk_desktop_files(100).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_name().unwrap(), "visible.txt");
        assert_eq!(sb.walk_desktop_metadata(100).unwrap().len(), 1);
        assert!(!desktop_share_eligible(".hidden/secret.txt"));
        assert!(!desktop_share_eligible("folder/note.TMP"));
        assert!(desktop_share_eligible("folder/visible.txt"));
        assert!(
            sb.open_read(".env").is_ok(),
            "explicit archived file behavior must remain unchanged"
        );
        assert_eq!(
            fs::read(root.path().join(".hidden/secret.txt")).unwrap(),
            b"hidden"
        );
    }

    #[test]
    fn archive_instance_exclusive_and_recovery_only_removes_owned_regular_stages() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("outside"), b"outside").unwrap();
        fs::write(root.path().join("real.txt"), b"real").unwrap();
        fs::write(root.path().join(".p2p-stage-aB123z"), b"orphan").unwrap();
        fs::create_dir(root.path().join("nested")).unwrap();
        fs::write(
            root.path().join("nested/.p2p-stage-A1B2C3D4E5F6"),
            b"orphan",
        )
        .unwrap();
        fs::write(root.path().join(".p2p-stage-not-a-tempfile"), b"keep").unwrap();
        fs::hard_link(
            outside.path().join("outside"),
            root.path().join(".p2p-stage-AbCd12"),
        )
        .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            outside.path().join("outside"),
            root.path().join(".p2p-stage-xy1234"),
        )
        .unwrap();
        let sb = SharedSandbox::new(root.path()).unwrap();
        let lock = sb.acquire_archive_instance().unwrap();
        assert!(sb.acquire_archive_instance().is_err());
        assert_eq!(sb.reap_archive_stages(&lock).unwrap(), 2);
        assert!(root.path().join(".p2p-stage-not-a-tempfile").exists());
        assert!(root.path().join(".p2p-stage-AbCd12").exists());
        assert_eq!(
            fs::read(outside.path().join("outside")).unwrap(),
            b"outside"
        );
        assert_eq!(fs::read(root.path().join("real.txt")).unwrap(), b"real");
        assert!(sb.open_read(ARCHIVE_INSTANCE_NAME).is_err());
        drop(lock);
        assert!(sb.acquire_archive_instance().is_ok());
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
