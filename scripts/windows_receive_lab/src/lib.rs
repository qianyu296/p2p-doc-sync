// No deployable library. This file only compiles native experiments as tests.
#![cfg(all(test, windows))]
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Cursor, Read, Write},
    mem::{offset_of, size_of, zeroed},
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
};
use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FileDispositionInformation, FileRenameInformation, NtCreateFile, NtSetInformationFile,
            FILE_CREATE, FILE_DISPOSITION_INFORMATION, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
            FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT,
        },
    },
    Win32::{
        Foundation::{
            CloseHandle, LocalFree, HANDLE, INVALID_HANDLE_VALUE, STATUS_OBJECT_NAME_COLLISION,
            STATUS_SUCCESS, UNICODE_STRING,
        },
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1,
            },
            GetTokenInformation, SetFileSecurityW, TokenUser, DACL_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER,
        },
        Storage::FileSystem::{
            CreateFileW, GetDriveTypeW, GetFileInformationByHandle, GetFileType,
            GetVolumeInformationByHandleW, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ADD_FILE,
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
            FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, FILE_TRAVERSE, FILE_TYPE_DISK, FILE_WRITE_ATTRIBUTES,
            FILE_WRITE_DATA, OPEN_EXISTING, SYNCHRONIZE,
        },
        System::{
            Ioctl::FSCTL_SET_REPARSE_POINT,
            Kernel::{OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE},
            Threading::{GetCurrentProcess, OpenProcessToken},
            WindowsProgramming::{DRIVE_FIXED, FILE_CREATED},
            IO::{DeviceIoControl, IO_STATUS_BLOCK},
        },
    },
};

type LabResult<T> = Result<T, LabError>;
#[derive(Debug)]
enum LabError {
    Invalid,
    Unauthorized,
    Cancelled,
    Integrity,
    Conflict,
    Native { step: &'static str, status: i32 },
    Os(io::Error),
    Boundary,
    Cleanup,
}
impl From<io::Error> for LabError {
    fn from(e: io::Error) -> Self {
        Self::Os(e)
    }
}

fn handle(file: &File) -> HANDLE {
    file.as_raw_handle() as HANDLE
}
fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().collect()
}
fn valid_name(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 255
        || name.starts_with('.')
        || name.starts_with("~$")
        || name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|c| c.is_control() || "/\\:<>\"|?*".contains(c))
    {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".tmp") || lower.ends_with(".uploading") {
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
    !base
        .strip_prefix("COM")
        .or_else(|| base.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}
fn info(file: &File) -> LabResult<BY_HANDLE_FILE_INFORMATION> {
    let mut data = unsafe { zeroed() };
    // SAFETY: valid owned handle, output points to correctly sized struct.
    if unsafe { GetFileInformationByHandle(handle(file), &mut data) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(data)
}
fn id(data: &BY_HANDLE_FILE_INFORMATION) -> (u32, u32, u32) {
    (
        data.dwVolumeSerialNumber,
        data.nFileIndexHigh,
        data.nFileIndexLow,
    )
}
fn verified_dir(file: &File) -> LabResult<BY_HANDLE_FILE_INFORMATION> {
    let data = info(file)?;
    if unsafe { GetFileType(handle(file)) } != FILE_TYPE_DISK
        || data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        || data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(LabError::Boundary);
    }
    Ok(data)
}
fn verified_stage(
    file: &File,
    volume: u32,
    exact_size: Option<u64>,
) -> LabResult<BY_HANDLE_FILE_INFORMATION> {
    let data = info(file)?;
    let size = (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
    if unsafe { GetFileType(handle(file)) } != FILE_TYPE_DISK
        || data.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || data.dwVolumeSerialNumber != volume
        || data.nNumberOfLinks != 1
        || exact_size.is_some_and(|expected| expected != size)
    {
        return Err(LabError::Boundary);
    }
    Ok(data)
}

// Only for an already-open directory + exactly one literal UTF-16 segment.
fn nt_relative(
    parent: &File,
    name: &OsStr,
    access: u32,
    share: u32,
    create: bool,
) -> LabResult<File> {
    let mut name = wide(name);
    if name.is_empty() || name.len() > 255 || name.iter().any(|c| [0, 47, 92, 58].contains(c)) {
        return Err(LabError::Invalid);
    }
    // A caller-supplied "." or ".." is NEVER a child operation.
    if name == [46] || name == [46, 46] {
        return Err(LabError::Invalid);
    }
    let count = (name.len() * 2) as u16;
    let string = UNICODE_STRING {
        Length: count,
        MaximumLength: count,
        Buffer: name.as_mut_ptr(),
    };
    let attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: handle(parent),
        ObjectName: &string,
        Attributes: (OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE) as u32,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let mut iosb: IO_STATUS_BLOCK = unsafe { zeroed() };
    let mut opened: HANDLE = null_mut();
    // Type-neutral open for directories: FILE_DIRECTORY_FILE plus
    // FILE_OPEN_REPARSE_POINT is not a documented user-mode combination.
    // Inspect returned directory type/attributes, never use a reparse handle.
    let options = FILE_SYNCHRONOUS_IO_NONALERT
        | FILE_OPEN_REPARSE_POINT
        | if create { FILE_NON_DIRECTORY_FILE } else { 0 };
    let status = unsafe {
        NtCreateFile(
            &mut opened,
            access | SYNCHRONIZE,
            &attrs,
            &mut iosb,
            null(),
            if create { FILE_ATTRIBUTE_NORMAL } else { 0 },
            share,
            if create { FILE_CREATE } else { FILE_OPEN },
            options,
            null(),
            0,
        )
    };
    // Synchronous opens are required; no asynchronous IO_STATUS_BLOCK escape.
    if status != STATUS_SUCCESS || opened.is_null() || opened == INVALID_HANDLE_VALUE {
        eprintln!("NtCreateFile(relative {}): NTSTATUS 0x{:08x}, access 0x{:08x}, share 0x{share:x}, options 0x{options:x}",
            if create { "stage create-new" } else { "directory open" }, status as u32, access | SYNCHRONIZE);
        return Err(if status == STATUS_OBJECT_NAME_COLLISION {
            LabError::Conflict
        } else {
            LabError::Native {
                step: if create {
                    "NtCreateFile(stage create-new)"
                } else {
                    "NtCreateFile(directory open)"
                },
                status,
            }
        });
    }
    // SAFETY: NtCreateFile succeeded and transferred ownership of valid handle.
    let file = unsafe { File::from_raw_handle(opened.cast()) };
    if create && iosb.Information != FILE_CREATED as usize {
        return Err(LabError::Boundary);
    }
    Ok(file)
}

struct Chain {
    generation: Arc<()>,
    // Drive and every ancestor/receive directory retained through rename.
    handles: Vec<File>,
    identities: Vec<(u32, u32, u32)>,
}
impl Chain {
    fn open(root: &Path) -> LabResult<Self> {
        // Trusted fixture has recorded the absolute local canonical location
        // before adversarial swaps. Never canonicalize the supplied path now.
        let mut parts = root.components();
        let drive = match parts.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => d,
                _ => return Err(LabError::Boundary),
            },
            _ => return Err(LabError::Boundary),
        };
        if parts.next() != Some(Component::RootDir) {
            return Err(LabError::Boundary);
        }
        let letter = char::from(drive);
        let ordinary = wide(OsStr::new(&format!("{letter}:\\\0")));
        if unsafe { GetDriveTypeW(ordinary.as_ptr()) } != DRIVE_FIXED {
            return Err(LabError::Boundary);
        }
        let volume_path = wide(OsStr::new(&format!("\\\\?\\{letter}:\\\0")));
        let raw = unsafe {
            CreateFileW(
                volume_path.as_ptr(),
                FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        let anchor = unsafe { File::from_raw_handle(raw.cast()) };
        let anchor_info = verified_dir(&anchor)?;
        let mut filesystem = [0u16; 64];
        let got = unsafe {
            GetVolumeInformationByHandleW(
                handle(&anchor),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                filesystem.as_mut_ptr(),
                filesystem.len() as u32,
            )
        };
        if got == 0 || filesystem[..5] != [78, 84, 70, 83, 0] {
            return Err(LabError::Boundary);
        }
        let mut chain = Self {
            generation: Arc::new(()),
            handles: vec![anchor],
            identities: vec![id(&anchor_info)],
        };
        for part in parts {
            let Component::Normal(name) = part else {
                return Err(LabError::Boundary);
            };
            chain.append(name, false)?;
        }
        chain.append(OsStr::new("MobileUploads"), true)?;
        chain.validate()?;
        Ok(chain)
    }
    fn append(&mut self, name: &OsStr, destination: bool) -> LabResult<()> {
        // FILE_LIST_DIRECTORY and FILE_TRAVERSE are real access, not only
        // attributes (metadata-only opens do not enforce share exclusions).
        let access = FILE_LIST_DIRECTORY
            | FILE_TRAVERSE
            | FILE_READ_ATTRIBUTES
            | if destination { FILE_ADD_FILE } else { 0 };
        let file = nt_relative(self.parent(), name, access, FILE_SHARE_READ, false)?;
        let data = verified_dir(&file)?;
        if data.dwVolumeSerialNumber != self.identities[0].0 {
            return Err(LabError::Boundary);
        }
        self.identities.push(id(&data));
        self.handles.push(file);
        Ok(())
    }
    fn parent(&self) -> &File {
        self.handles.last().expect("anchor")
    }
    fn volume(&self) -> u32 {
        self.identities[0].0
    }
    fn validate(&self) -> LabResult<()> {
        for (file, identity) in self.handles.iter().zip(&self.identities) {
            if id(&verified_dir(file)?) != *identity {
                return Err(LabError::Boundary);
            }
        }
        Ok(())
    }
}

// Source name is random and in a reserved namespace. Create-new only;
// exclusive handle held entire time. No path reopen or path cleanup.
struct Stage {
    file: Option<File>,
    original: (u32, u32, u32),
    original_parent: (u32, u32, u32),
    parent_generation: Arc<()>,
}
impl Stage {
    fn new(chain: &Chain) -> LabResult<Self> {
        chain.validate()?;
        Self::create_relative(chain)
    }
    fn create_relative(chain: &Chain) -> LabResult<Self> {
        let mut bytes = [0u8; 16];
        OsRng.fill_bytes(&mut bytes);
        let name = format!(
            ".p2p-stage-{}",
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
        let file = nt_relative(
            chain.parent(),
            OsStr::new(&name),
            FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | DELETE,
            0,
            true,
        )?;
        let original = id(&verified_stage(&file, chain.volume(), Some(0))?);
        Ok(Self {
            file: Some(file),
            original,
            original_parent: *chain.identities.last().expect("parent identity"),
            parent_generation: chain.generation.clone(),
        })
    }
    fn file(&self) -> &File {
        self.file.as_ref().expect("owned stage")
    }
    fn verify(&self, chain: &Chain, size: Option<u64>) -> LabResult<()> {
        if !Arc::ptr_eq(&self.parent_generation, &chain.generation)
            || id(&verified_dir(chain.parent())?) != self.original_parent
            || id(&verified_stage(self.file(), chain.volume(), size)?) != self.original
        {
            return Err(LabError::Boundary);
        }
        Ok(())
    }
    fn write_body(
        &mut self,
        chain: &Chain,
        mut source: impl Read,
        size: u64,
        sha: [u8; 32],
    ) -> LabResult<()> {
        const MAX: u64 = 10 * 1024 * 1024 * 1024;
        if size > MAX {
            return Err(LabError::Invalid);
        }
        let mut left = size;
        let mut hash = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let want = if left == 0 {
                1
            } else {
                left.min(buf.len() as u64) as usize
            };
            let n = source
                .read(&mut buf[..want])
                .map_err(|_| LabError::Integrity)?;
            if n == 0 {
                if left != 0 {
                    return Err(LabError::Integrity);
                }
                break;
            }
            if left == 0 || n > want {
                return Err(LabError::Integrity);
            }
            self.file.as_mut().unwrap().write_all(&buf[..n])?;
            hash.update(&buf[..n]);
            left -= n as u64;
        }
        if <[u8; 32]>::from(hash.finalize()) != sha {
            return Err(LabError::Integrity);
        }
        self.file().sync_all()?;
        self.verify(chain, Some(size))
    }
    fn discard(&mut self) -> LabResult<()> {
        if let Some(file) = self.file.take() {
            // Handle-only cleanup of the exact stage inode. Never select a
            // replacement via a path; if unexpected identity/link count,
            // report cleanup unconfirmed rather than delete anything.
            let current = info(&file)?;
            if id(&current) != self.original
                || current.nNumberOfLinks != 1
                || current.dwFileAttributes
                    & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)
                    != 0
            {
                return Err(LabError::Cleanup);
            }
            let disposition = FILE_DISPOSITION_INFORMATION { DeleteFile: 1 };
            let mut iosb = unsafe { zeroed() };
            let status = unsafe {
                NtSetInformationFile(
                    handle(&file),
                    &mut iosb,
                    (&disposition as *const FILE_DISPOSITION_INFORMATION).cast(),
                    size_of::<FILE_DISPOSITION_INFORMATION>() as u32,
                    FileDispositionInformation,
                )
            };
            if status != STATUS_SUCCESS {
                eprintln!(
                    "NtSetInformationFile(FileDispositionInformation) failed: NTSTATUS 0x{:08x}",
                    status as u32
                );
                return Err(LabError::Cleanup);
            }
            drop(file);
        }
        Ok(())
    }
    fn publish(&mut self, chain: &Chain, name: &str, size: u64) -> LabResult<()> {
        // Documented *same-directory* form: source handle's original link
        // determines the destination parent. Do NOT pass a parent handle:
        // IopOpenLinkOrRenameTarget would try reopening that directory with
        // FILE_ADD_FILE/FILE_WRITE_DATA, conflicting with the retained guard.
        // All original parent/ancestor handles and their no-write/no-delete
        // share exclusions remain in force; no path or share-mode fallback.
        self.rename_native(chain, name, size, false)
    }

    // The non-null form is used only by the differential regression probe
    // below. The candidate publish() method never chooses it.
    fn rename_native(
        &mut self,
        chain: &Chain,
        name: &str,
        size: u64,
        explicit_parent_probe: bool,
    ) -> LabResult<()> {
        if !valid_name(name) {
            return Err(LabError::Invalid);
        }
        chain.validate()?;
        self.verify(chain, Some(size))?;
        let encoded = wide(OsStr::new(name));
        let offset = offset_of!(FILE_RENAME_INFORMATION, FileName);
        // Aligned variable-length buffer, includes full native struct plus
        // exact trailing UTF-16 (length in bytes, no trailing NUL).
        let total = size_of::<FILE_RENAME_INFORMATION>() + encoded.len() * 2;
        let mut words = vec![0usize; total.div_ceil(size_of::<usize>())];
        let ptr = words.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        unsafe {
            (*ptr).Anonymous.ReplaceIfExists = 0;
            (*ptr).RootDirectory = if explicit_parent_probe {
                handle(chain.parent())
            } else {
                null_mut()
            };
            (*ptr).FileNameLength = (encoded.len() * 2) as u32;
            std::ptr::copy_nonoverlapping(
                encoded.as_ptr(),
                words.as_mut_ptr().cast::<u8>().add(offset).cast::<u16>(),
                encoded.len(),
            );
        }
        let mut iosb: IO_STATUS_BLOCK = unsafe { zeroed() };
        let status = unsafe {
            NtSetInformationFile(
                handle(self.file()),
                &mut iosb,
                ptr.cast(),
                total as u32,
                FileRenameInformation,
            )
        };
        let step = if explicit_parent_probe {
            "NtSetInformationFile(FileRenameInformation, explicit-parent control)"
        } else {
            "NtSetInformationFile(FileRenameInformation, same-parent NULL root)"
        };
        eprintln!("{step}: NTSTATUS 0x{:08x}", status as u32);
        if status != STATUS_SUCCESS {
            return Err(if status == STATUS_OBJECT_NAME_COLLISION {
                LabError::Conflict
            } else {
                LabError::Native { step, status }
            });
        }
        // On success publication already happened. Disarm cleanup BEFORE any
        // further receipt checks. Never delete the newly published target.
        drop(self.file.take());
        Ok(())
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = self.discard();
    }
}

// Test-only model of generation/authorization serialization. Not a new
// production registry: live ACL integration remains a separate requirement.
struct GateState {
    generation: Arc<()>,
    upload: bool,
    cancelled: bool,
    published: bool,
}
struct Gate(Mutex<GateState>);
impl Gate {
    fn new() -> Self {
        Self(Mutex::new(GateState {
            generation: Arc::new(()),
            upload: true,
            cancelled: false,
            published: false,
        }))
    }
    fn capture(&self) -> LabResult<Arc<()>> {
        let current = self.0.lock().unwrap();
        if !current.upload {
            return Err(LabError::Unauthorized);
        }
        Ok(current.generation.clone())
    }
    fn revoke(&self) {
        let mut current = self.0.lock().unwrap();
        current.upload = false;
        current.generation = Arc::new(());
    }
    fn cancel(&self) -> bool {
        let mut current = self.0.lock().unwrap();
        if current.published {
            return false;
        }
        current.cancelled = true;
        true
    }
    fn commit(
        &self,
        id: &Arc<()>,
        stage: &mut Stage,
        chain: &Chain,
        name: &str,
        size: u64,
    ) -> LabResult<()> {
        let mut current = self.0.lock().unwrap();
        if current.cancelled {
            return Err(LabError::Cancelled);
        }
        if !current.upload || !Arc::ptr_eq(id, &current.generation) {
            return Err(LabError::Unauthorized);
        }
        let result = stage.publish(chain, name, size);
        if result.is_ok() {
            current.published = true;
        }
        drop(current);
        result
    }
}

// Test setup ONLY: restrict disposable fixture root to current process user
// and SYSTEM, with inheritable ACEs. No account SID is logged or persisted.
// These paths are created exclusively by the lab before any adversarial swap.
fn private_fixture_dacl(path: &Path) -> LabResult<()> {
    let mut raw = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    struct Token(HANDLE);
    impl Drop for Token {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    let token = Token(raw);
    let mut required = 0;
    unsafe {
        GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut required);
    }
    if required == 0 || required > 65536 {
        return Err(LabError::Boundary);
    }
    let mut storage = vec![0usize; (required as usize).div_ceil(size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            storage.as_mut_ptr().cast(),
            required,
            &mut required,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let user = unsafe { &*storage.as_ptr().cast::<TOKEN_USER>() };
    let mut sid = null_mut();
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    // ConvertSidToStringSidW promises a LocalAlloc'd NUL-terminated string.
    let mut len = 0;
    while unsafe { *sid.add(len) } != 0 {
        len += 1;
    }
    let text = String::from_utf16(unsafe { std::slice::from_raw_parts(sid, len) })
        .map_err(|_| LabError::Boundary);
    unsafe {
        LocalFree(sid.cast());
    }
    let text = text?;
    let sddl = wide(OsStr::new(&format!(
        "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{text})\0"
    )));
    let mut descriptor = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let target: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let result = unsafe {
        SetFileSecurityW(
            target.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        )
    };
    let error = io::Error::last_os_error();
    unsafe {
        LocalFree(descriptor);
    }
    if result == 0 {
        return Err(error.into());
    }
    Ok(())
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    outside: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        private_fixture_dacl(&base).unwrap();
        let root = base.join("root");
        let outside = base.join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::create_dir(root.join("MobileUploads")).unwrap();
        Self {
            _temp: temp,
            root,
            outside,
        }
    }
    fn dir(&self) -> PathBuf {
        self.root.join("MobileUploads")
    }
    fn chain(&self) -> Chain {
        Chain::open(&self.root).unwrap()
    }
}
fn sha(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}
fn native_failure(error: &LabError) {
    // Explicitly read diagnostic variants for test logs; no path or secret.
    match error {
        LabError::Native { step, status } => eprintln!("{step}: NTSTATUS 0x{:08x}", *status as u32),
        LabError::Os(e) => eprintln!("native OS code {:?}", e.raw_os_error()),
        _ => eprintln!("non-native rejection {error:?}"),
    }
}

#[test]
fn exact_body_unicode_no_clobber_empty_and_target_hardlink() {
    let f = Fixture::new();
    // Trusted fixture setup only, before opening the restrictive directory
    // chain. Creating a NEW hard link requires destination-directory write
    // access, so doing this after the deny-share-write guard correctly fails.
    // Test the intended adversarial case: an existing hardlink target before
    // receive. All receive/rename/cleanup operations retain the same guard.
    let original = f.outside.join("original");
    let hard = f.dir().join("hard");
    fs::write(&original, b"outside").unwrap();
    fs::hard_link(&original, &hard).unwrap();
    let original_info = info(&File::open(&original).unwrap()).unwrap();
    let hard_info = info(&File::open(&hard).unwrap()).unwrap();
    assert_eq!(id(&original_info), id(&hard_info));
    assert_eq!(original_info.nNumberOfLinks, 2);
    assert_eq!(hard_info.nNumberOfLinks, 2);
    let chain = f.chain();
    let gate = Gate::new();
    let gen = gate.capture().unwrap();
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b"abc"), 3, sha(b"abc"))
        .unwrap();
    gate.commit(&gen, &mut stage, &chain, "汉字 📚.txt", 3)
        .unwrap();
    assert_eq!(fs::read(f.dir().join("汉字 📚.txt")).unwrap(), b"abc");
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b"x"), 1, sha(b"x"))
        .unwrap();
    assert!(matches!(
        gate.commit(&gen, &mut stage, &chain, "汉字 📚.txt", 1),
        Err(LabError::Conflict)
    ));
    stage.discard().unwrap();
    assert_eq!(fs::read(f.dir().join("汉字 📚.txt")).unwrap(), b"abc");
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b""), 0, sha(b""))
        .unwrap();
    assert!(matches!(
        gate.commit(&gen, &mut stage, &chain, "hard", 0),
        Err(LabError::Conflict)
    ));
    stage.discard().unwrap();
    assert_eq!(fs::read(&original).unwrap(), b"outside");
    assert_eq!(fs::read(&hard).unwrap(), b"outside");
    let still_original = info(&File::open(&original).unwrap()).unwrap();
    let still_hard = info(&File::open(&hard).unwrap()).unwrap();
    assert_eq!(id(&still_original), id(&original_info));
    assert_eq!(id(&still_hard), id(&hard_info));
    assert_eq!(still_original.nNumberOfLinks, 2);
    assert_eq!(still_hard.nNumberOfLinks, 2);
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b""), 0, sha(b""))
        .unwrap();
    gate.commit(&gen, &mut stage, &chain, "empty.txt", 0)
        .unwrap();
    assert_eq!(fs::read(f.dir().join("empty.txt")).unwrap(), b"");
    assert_eq!(fs::read_dir(f.dir()).unwrap().count(), 3);
}

#[test]
fn interruption_bad_hash_eof_raw_name_and_generation_revoke() {
    let f = Fixture::new();
    let chain = f.chain();
    for data in [b"ab".as_slice(), b"abcd".as_slice(), b"bad".as_slice()] {
        let mut stage = Stage::new(&chain).unwrap();
        assert!(matches!(
            stage.write_body(&chain, Cursor::new(data), 3, sha(b"abc")),
            Err(LabError::Integrity)
        ));
        stage.discard().unwrap();
    }
    struct Broken(bool);
    impl Read for Broken {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if !self.0 {
                self.0 = true;
                out[0] = b'a';
                return Ok(1);
            }
            Err(io::ErrorKind::ConnectionReset.into())
        }
    }
    let mut stage = Stage::new(&chain).unwrap();
    assert!(matches!(
        stage.write_body(&chain, Broken(false), 3, sha(b"abc")),
        Err(LabError::Integrity)
    ));
    stage.discard().unwrap();
    for n in [
        "../escape",
        "/escape",
        "x/y",
        "x\\y",
        "C:hi",
        "CON.txt",
        "a.",
        ".p2p-stage-a",
        "a\0",
    ] {
        assert!(!valid_name(n));
    }
    let gate = Gate::new();
    let gen = gate.capture().unwrap();
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b"abc"), 3, sha(b"abc"))
        .unwrap();
    gate.revoke();
    assert!(matches!(
        gate.commit(&gen, &mut stage, &chain, "never.txt", 3),
        Err(LabError::Unauthorized)
    ));
    stage.discard().unwrap();
    assert_eq!(fs::read_dir(f.dir()).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&f.outside).unwrap().count(), 0);
}

// Test fixture junction setter. No shell, no user paths. Native mount point
// reparse buffer with only synthetic sibling within the disposable fixture.
fn set_junction(path: &Path, target: &Path, access: u32) -> LabResult<()> {
    let file = OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let print = target
        .to_str()
        .ok_or(LabError::Invalid)?
        .strip_prefix("\\\\?\\")
        .ok_or(LabError::Invalid)?;
    let substitute = format!("\\??\\{print}");
    let sub = wide(OsStr::new(&substitute));
    let display = wide(OsStr::new(print));
    let sub_bytes = (sub.len() * 2) as u16;
    let display_bytes = (display.len() * 2) as u16;
    let mut payload = Vec::new();
    payload.extend_from_slice(&0xA0000003u32.to_le_bytes()); // MOUNT_POINT tag
    payload.extend_from_slice(&(8 + sub_bytes + 2 + display_bytes + 2).to_le_bytes());
    payload.extend_from_slice(&0u16.to_le_bytes());
    payload.extend_from_slice(&0u16.to_le_bytes());
    payload.extend_from_slice(&sub_bytes.to_le_bytes());
    payload.extend_from_slice(&(sub_bytes + 2).to_le_bytes());
    payload.extend_from_slice(&display_bytes.to_le_bytes());
    for unit in sub.into_iter().chain([0]).chain(display).chain([0]) {
        payload.extend_from_slice(&unit.to_le_bytes());
    }
    let mut returned = 0;
    let result = unsafe {
        DeviceIoControl(
            handle(&file),
            FSCTL_SET_REPARSE_POINT,
            payload.as_ptr().cast(),
            payload.len() as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

#[test]
fn preexisting_junction_is_rejected_and_never_writes_outside() {
    let f = Fixture::new();
    set_junction(
        &f.dir(),
        &f.outside,
        FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES,
    )
    .unwrap();
    assert!(Chain::open(&f.root).is_err());
    assert_eq!(fs::read_dir(&f.outside).unwrap().count(), 0);
    fs::remove_dir(f.dir()).unwrap(); // removes test junction itself
}

#[test]
fn held_ancestor_and_parent_rename_swap_denied() {
    let f = Fixture::new();
    let chain = f.chain();
    let moved = f.root.with_file_name("moved");
    assert!(
        fs::rename(&f.root, &moved).is_err(),
        "held ancestor rename succeeded"
    );
    assert!(
        fs::rename(f.dir(), f.root.join("moved-mobile")).is_err(),
        "held parent rename succeeded"
    );
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b"abc"), 3, sha(b"abc"))
        .unwrap();
    stage.publish(&chain, "ok.txt", 3).unwrap();
    assert_eq!(fs::read(f.dir().join("ok.txt")).unwrap(), b"abc");
}

#[test]
fn reparse_conversion_after_validation_probe() {
    let f = Fixture::new();
    let chain = f.chain();
    chain.validate().unwrap();
    // Share exclusions do not cover all metadata rights. Try a narrower
    // FILE_WRITE_ATTRIBUTES reparse operation on empty destination AFTER
    // validation. If accepted, probe the real relative native create rather
    // than silently counting a precheck as proof of atomic containment.
    match set_junction(&f.dir(), &f.outside, FILE_WRITE_ATTRIBUTES) {
        Err(e) => {
            native_failure(&e);
        }
        Ok(()) => {
            assert!(chain.validate().is_err());
            match Stage::create_relative(&chain) {
                Ok(mut stage) => {
                    // Observe before deleting the lab stage; cleanup must
                    // not disguise an escaped creation.
                    let escaped = fs::read_dir(&f.outside).unwrap().count() != 0;
                    stage.discard().unwrap();
                    assert!(
                        !escaped,
                        "descriptor-relative create wrote through a junction"
                    );
                }
                Err(e) => native_failure(&e),
            }
            // Never accept any native mutation under redirected destination.
            assert_eq!(fs::read_dir(&f.outside).unwrap().count(), 0);
            drop(chain);
            fs::remove_dir(f.dir()).unwrap();
            return;
        }
    }
    assert_eq!(fs::read_dir(&f.outside).unwrap().count(), 0);
}

#[test]
fn target_junction_and_concurrent_parent_swap_never_escape() {
    let f = Fixture::new();
    let target = f.dir().join("redirect");
    fs::create_dir(&target).unwrap();
    set_junction(&target, &f.outside, FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES).unwrap();
    let chain = f.chain();
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b"abc"), 3, sha(b"abc"))
        .unwrap();
    assert!(stage.publish(&chain, "redirect", 3).is_err());
    stage.discard().unwrap();
    assert_eq!(fs::read_dir(&f.outside).unwrap().count(), 0);
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b"abc"), 3, sha(b"abc"))
        .unwrap();
    let parent = f.dir();
    let moved = f.root.join("moved-mobile");
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let actor_barrier = barrier.clone();
    let actor = std::thread::spawn(move || {
        actor_barrier.wait();
        let mut any = false;
        for _ in 0..64 {
            if fs::rename(&parent, &moved).is_ok() {
                any = true;
                break;
            }
        }
        any
    });
    barrier.wait();
    let outcome = stage.publish(&chain, "race.txt", 3);
    let moved = actor.join().unwrap();
    assert!(
        !moved,
        "concurrent rename of held receive directory succeeded"
    );
    outcome.unwrap();
    assert_eq!(fs::read(f.dir().join("race.txt")).unwrap(), b"abc");
    assert_eq!(fs::read_dir(&f.outside).unwrap().count(), 0);
    drop(chain);
    fs::remove_dir(target).unwrap();
}

#[test]
fn cancellation_before_publish_and_late_commit_cannot_delete() {
    let f = Fixture::new();
    let chain = f.chain();
    let gate = Gate::new();
    let generation = gate.capture().unwrap();
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b"body"), 4, sha(b"body"))
        .unwrap();
    assert!(gate.cancel());
    assert!(matches!(
        gate.commit(&generation, &mut stage, &chain, "cancelled.txt", 4),
        Err(LabError::Cancelled)
    ));
    stage.discard().unwrap();
    assert_eq!(fs::read_dir(f.dir()).unwrap().count(), 0);
    let gate = Gate::new();
    let generation = gate.capture().unwrap();
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b"body"), 4, sha(b"body"))
        .unwrap();
    gate.commit(&generation, &mut stage, &chain, "committed.txt", 4)
        .unwrap();
    assert!(!gate.cancel());
    stage.discard().unwrap();
    assert_eq!(fs::read(f.dir().join("committed.txt")).unwrap(), b"body");
}

#[test]
fn file_symlink_target_if_runner_grants_privilege() {
    let f = Fixture::new();
    let outside = f.outside.join("existing");
    fs::write(&outside, b"protected").unwrap();
    let target = f.dir().join("alias");
    if let Err(error) = std::os::windows::fs::symlink_file(&outside, &target) {
        if error.raw_os_error() == Some(1314) {
            eprintln!("SKIP file symlink: runner denied SeCreateSymbolicLinkPrivilege; mandatory junction tests remain");
            return;
        }
        panic!("fixture symlink failed: OS code {:?}", error.raw_os_error());
    }
    let chain = f.chain();
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b"x"), 1, sha(b"x"))
        .unwrap();
    assert!(stage.publish(&chain, "alias", 1).is_err());
    stage.discard().unwrap();
    assert_eq!(fs::read(&outside).unwrap(), b"protected");
}

#[test]
fn native_rename_differential_keeps_identical_share_guard_and_original_parent() {
    let f = Fixture::new();
    let chain = f.chain();
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b"verified"), 8, sha(b"verified"))
        .unwrap();
    let old = stage.rename_native(&chain, "old-control.txt", 8, true);
    assert!(
        matches!(
            old,
            Err(LabError::Native {
                status: windows_sys::Win32::Foundation::STATUS_SHARING_VIOLATION,
                ..
            })
        ),
        "expected old explicit-parent native form to fail under the pinned share guard: {old:?}"
    );
    assert!(!f.dir().join("old-control.txt").exists());
    let moved = f.root.join("moved-control");
    assert!(
        fs::rename(f.dir(), &moved).is_err(),
        "share-delete guard weakened"
    );
    // The exact same open stage and exact same held ancestor/parent handles.
    stage.publish(&chain, "same-parent.txt", 8).unwrap();
    assert_eq!(
        fs::read(f.dir().join("same-parent.txt")).unwrap(),
        b"verified"
    );
    assert_eq!(fs::read_dir(f.dir()).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&f.outside).unwrap().count(), 0);
}

#[test]
fn stage_refuses_different_held_parent_generation() {
    let f = Fixture::new();
    let chain = f.chain();
    // Other controlled root on same volume: root identity, not just volume,
    // must match the chain used to create the stage.
    fs::create_dir(f.outside.join("MobileUploads")).unwrap();
    let wrong = Chain::open(&f.outside).unwrap();
    let mut stage = Stage::new(&chain).unwrap();
    stage
        .write_body(&chain, Cursor::new(b"verified"), 8, sha(b"verified"))
        .unwrap();
    assert!(matches!(
        stage.publish(&wrong, "wrong.txt", 8),
        Err(LabError::Boundary)
    ));
    stage.discard().unwrap();
    assert_eq!(fs::read_dir(f.dir()).unwrap().count(), 0);
    assert_eq!(
        fs::read_dir(f.outside.join("MobileUploads"))
            .unwrap()
            .count(),
        0
    );
}
