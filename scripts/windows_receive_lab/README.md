# Windows NTFS receive laboratory — test code only

**Not a Windows receive implementation for the shipped app.** This independent
Cargo package has no production code (entire native module is
`cfg(all(test, windows))`). It does not alter workspace dependencies,
shared-core, live owner permissions, sync, mobile UI, or trusted P2P v3.
No network operations. The target is a real Windows 11 / Windows Server
local NTFS lab, not FAT/exFAT, SMB, UNC, mapped network volume, WSL, or an
assumption that cross-compilation verifies filesystem semantics.

## Run on Windows x64 CI

```powershell
cargo test --locked --manifest-path scripts/windows_receive_lab/Cargo.toml -- --nocapture --test-threads=1
```

Do not publish an application artifact or add this crate to the production
workspace. The fixture only writes synthetic files in a disposable temp
directory with a protected/inheritable DACL for the current process account
and SYSTEM. No real shared folders, credentials, user data, network, or
administrator access are expected. If a runner denies file symlink creation
(error 1314), the optional file-symlink subtest prints **SKIP**; the mandatory
NTFS mount-point/junction tests still must run and pass. If the local NTFS
volume check, native handle open, DACL or mandatory junction creation fails,
that is a failed lab, not evidence of compatibility.

Cross-target checks performed on Linux with the existing x64 MSVC Rust
standard library and cached windows-sys 0.59 bindings:

```bash
cargo check --locked --offline --manifest-path scripts/windows_receive_lab/Cargo.toml --target x86_64-pc-windows-msvc --tests
cargo clippy --locked --offline --manifest-path scripts/windows_receive_lab/Cargo.toml --target x86_64-pc-windows-msvc --tests -- -D warnings
```

These compile the real Windows-only test code (including actual native ABI
calls). They do not link/run the test executable. Windows execution is
still required.

## Experimental approach

- Accept only a recorded absolute local fixed-drive root from test fixture
  setup; no late path canonicalization that could bless a changed junction.
  Open drive root then one actual directory component at a time with
  `NtCreateFile`, `OBJECT_ATTRIBUTES.RootDirectory`, `OBJ_DONT_REPARSE`,
  `FILE_OPEN_REPARSE_POINT`; validate actual disk, directory and no reparse
  attributes, volume identity. Type-neutral ancestor opens avoid the
  unsupported/undocumented user-mode `FILE_DIRECTORY_FILE |
  FILE_OPEN_REPARSE_POINT` combination. Retain all handles through publish
  with real directory list/traverse rights (not only metadata rights) and
  deny share-write/share-delete, except trusted fixed volume anchor.
- Private synthetic root DACL pre-provisioned by trusted test fixture;
  same-parent random reserved create-new stage via actual parent handle,
  exclusive file sharing, no pathname reopening, exact file identity,
  single hardlink, no reparse. Reject literal nonportable filenames;
  preserve Chinese and other valid Unicode. Bounded write/hash and exact
  declared size + EOF, stage fsync before final validation.
- Publish with actual `NtSetInformationFile(FileRenameInformation)` using
  the windows-sys ABI, aligned variable-length `FILE_RENAME_INFORMATION`,
  **NULL RootDirectory for same-directory rename**, exact literal UTF-16
  filename and no replace. Destination parent is the source handle's
  original directory link. Keep the original chain generation and directory
  identity pinned; no fallback to path-based move or weaker sharing. On successful rename disarm
  deletion; explicit stage deletion on error uses only retained file handle
  and verifies original identity/one link. No path-based delete.
- A **synthetic** test gate holds authorization/generation mutex through
  native publication, checks cancellation/revoke before publication and
  does not erase a successful commit. This is not a replacement for the
  actual `OwnerDeviceState` and configured sandbox generation integration.

## Ten actual-native test cases

1. Exact Unicode/empty file, existing normal and hardlink target preserved.
2. Hash/length/EOF mismatch, reader interruption after one byte, literal
   unsafe names rejected, synthetic generation revocation.
3. Preexisting directory junction refused, sibling temp directory untouched.
4. Retained actual ancestor and parent deny concurrent path rename.
5. Attempt to set a mount-point reparse tag with metadata access after final
   validation. If successful, test the native relative create directly and
   inspect the sibling **before** cleanup; a creation outside the held
   original directory is a failure. A denied mutation is logged as a probe,
   not as proof of every reparse race on every Windows version.
6. Preexisting target junction and concurrent rename thread competing with
   publish: no clobber/escape.
7. Cancel prior to commit, reject late cancel without deleting committed data.
8. Optional real file symlink destination test (runner privilege required).
9. Differential test on the same stage and same pinned directory handles:
   old non-null RootDirectory must give STATUS_SHARING_VIOLATION on the
   tested Windows build; documented NULL RootDirectory same-parent
   operation must succeed with the exact same share restrictions.
10. Reject a stage offered a different held parent/chain generation even
    when both directories are on the same local NTFS volume.

### First Windows run and corrected candidate

Run 52803196454 (job 163445715671) on the isolated Windows CI had four
successful rejection/cleanup tests but four publication tests returned
`STATUS_SHARING_VIOLATION (0xC0000043)` at the native rename, after stage
creation, exact verification and fsync succeeded. Microsoft documents that
a non-null RootDirectory triggers an internal target directory reopen with
write/add-file access. This conflicts with the retained deny-share-write
handle. The documented same-directory variant uses a NULL RootDirectory
and a single relative filename and is specified to use the source link's
original parent. Accordingly the candidate now selects that form while
keeping all original handles/share guards and the exact originally held
parent generation. No production runtime changes; second native run needed.
The differential test explicitly reproduces the first failure before
testing the corrected path, without a weaker-share retry. NTSTATUS and
syscall-step diagnostics identify the exact failed operation without
exposing any source/target path, identity, or credential.

Second Windows run 52804035712 (job 163448576558): 9/10 tests passed.
The old explicit-parent control returned `0xC0000043`, and same-parent
NULL RootDirectory publication succeeded. The remaining failure was the
test fixture's ordinary `fs::hard_link` creation *after* the restrictive
directory chain opened, at source line 767, with Win32 ERROR_SHARING_VIOLATION
32. This is a fixture preparation error, not a receive/publish failure:
the temp destination parent denied the internal write-access directory
open. The corrected test creates the synthetic pre-existing hard link
before acquisition of the restrictive chain, then validates alias and
original file identity/link counts both before and after guarded no-clobber
publication. Same guard held during all receive/publish/cleanup work.
No production safety setting changed. Third native test run pending.

## Security boundary and remaining blockers

This is a *candidate* for verification. The documented contract for
directory-relative names and reparse controls does not establish all
concurrent NTFS behavior, filter drivers, volume mount alias changes,
reparse changes to held parent directories, or all Windows versions.

In particular, Windows sharing rules do not fence every attribute/metadata
operation; metadata-only handles cannot provide ordinary deny-delete
enforcement. No claim of reparse immutability follows from deny-share flags.
The reparse probe tests this exact gap, but successful tests on one build
are not a universal guarantee. An independent review must establish and
test a supported deployment boundary (protected configured directory and
ancestors, trusted OS volume, no hostile same-account/administrator
mutation, actual supported filesystem/build).

A named stage, unlike Linux O_TMPFILE, may survive abrupt termination before
handle-based disposition. Do not add an unsafe named-file reaper; durable
private stage ownership and safe recovery design are still required.
A verified rename receipt also needs a documented durability/reconciliation
design. An arbitrary blocking reader lacks network cancellation/deadline
guarantees. Additional production gates include actual owner ACL/root
epoch validation, admission/aggregate bounds, live grant revocation,
explicit user consent, UI/protocol versioning, and the independent
MobileUploads automatic archive exclusion. Do not enable upload on v3.

Official Windows documentation used (not API behavior claims beyond these contracts):

- [NtCreateFile (user mode)](https://learn.microsoft.com/windows/win32/api/winternl/nf-winternl-ntcreatefile)
- [OBJECT_ATTRIBUTES / OBJ_DONT_REPARSE](https://learn.microsoft.com/windows/win32/api/ntdef/ns-ntdef-_object_attributes)
- [CreateFileW sharing and reparse flags](https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createfilew)
- [NtSetInformationFile](https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntsetinformationfile)
- [FILE_RENAME_INFORMATION](https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information)
- [MS-FSA FileRenameInformation: source-parent case and destination-directory reopen](https://learn.microsoft.com/openspecs/windows_protocols/ms-fsa/87f86c9b-6c2a-4803-84b7-131a74a434fa)
- [FILE_DISPOSITION_INFORMATION](https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information)
- [FSCTL_SET_REPARSE_POINT](https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-fsctl_set_reparse_point)
- [Windows reparse point operations](https://learn.microsoft.com/windows/win32/fileio/reparse-point-operations)
- [MS-FSA FSCTL_SET_REPARSE_POINT](https://learn.microsoft.com/openspecs/windows_protocols/ms-fsa/4aeefef8-92c3-4abc-af7a-a610caf8a165)
