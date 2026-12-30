import 'dart:ffi';
import 'dart:io';

import 'package:ffi/ffi.dart';

const archiveResumeTtl = Duration(days: 7);
const archiveResumeMaxBytes = 10 * 1024 * 1024 * 1024;
const archiveResumeMaxEntries = 1024;
const _gateName = 'resume-maintenance.lock';
const _payloadExtensions = ['part', 'json', 'json.tmp'];
final _scopeName = RegExp(r'^([0-9a-f]{64})\.(part|json(?:\.tmp)?|lock)$');
final _keyName = RegExp(r'^[0-9a-f]{64}$');

String _path(Directory root, String name) =>
    '${root.path}${Platform.pathSeparator}$name';

Future<Directory?> _canonicalRoot(Directory root, {required bool create}) async {
  var type = await FileSystemEntity.type(root.path, followLinks: false);
  if (type == FileSystemEntityType.notFound && create) {
    await root.create(recursive: true);
    type = await FileSystemEntity.type(root.path, followLinks: false);
  }
  if (type == FileSystemEntityType.notFound) return null;
  if (type != FileSystemEntityType.directory) {
    throw const FileSystemException('Invalid private resume directory');
  }
  return Directory(await root.resolveSymbolicLinks());
}

// A cache gate/key must be an ordinary file. Avoid traversing links or treating
// any unknown directory/file as cache state. The root is app-private, not an
// arbitrary user download directory.
Future<FileStat?> _ordinaryStat(File file) async {
  final type = await FileSystemEntity.type(file.path, followLinks: false);
  if (type == FileSystemEntityType.notFound) return null;
  if (type != FileSystemEntityType.file) {
    throw const FileSystemException('Invalid private resume file');
  }
  final stat = await file.stat();
  if (stat.type != FileSystemEntityType.file) {
    throw const FileSystemException('Invalid private resume file');
  }
  return stat;
}

abstract class _Lease {
  Future<void> close();
}

class _WindowsLease implements _Lease {
  RandomAccessFile? _handle;
  _WindowsLease(RandomAccessFile handle) : _handle=handle;

  @override
  Future<void> close() async {
    final handle=_handle;
    _handle=null;
    await handle?.close();
  }
}

typedef _OpenC = Int32 Function(Pointer<Utf8>, Int32);
typedef _OpenDart = int Function(Pointer<Utf8>, int);
typedef _FlockC = Int32 Function(Int32, Int32);
typedef _FlockDart = int Function(int, int);
typedef _CloseC = Int32 Function(Int32);
typedef _CloseDart = int Function(int);

/// Dart FileLock uses process-scoped fcntl locks on POSIX: separate isolates
/// can both acquire one, and closing another handle may unlock the first.
/// Use flock (an open-file-description lock) on the actual Android target and
/// Linux host test runner, so independent isolates/processes really exclude
/// one another. Windows FileLock locks the individual handle and is safe here.
/// The stable gate is never unlinked.
class _PosixLease implements _Lease {
  static final DynamicLibrary _libc = Platform.isAndroid
      ? DynamicLibrary.open('libc.so')
      : DynamicLibrary.process();
  static final _open = _libc.lookupFunction<_OpenC, _OpenDart>('open');
  static final _flock = _libc.lookupFunction<_FlockC, _FlockDart>('flock');
  static final _close = _libc.lookupFunction<_CloseC, _CloseDart>('close');

  int? _fd;
  _PosixLease(int fd) : _fd=fd;

  // O_RDWR | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC; no O_CREAT (the regular,
  // empty file has already been created). Linux/Android ARM and ARM64 use
  // their own O_NOFOLLOW value, distinct from the generic/x86 Linux header.
  // Darwin has its own flag values.
  static int _openFlags() {
    if (Platform.isLinux || Platform.isAndroid) {
      final abi = Abi.current();
      final arm = abi == Abi.androidArm ||
          abi == Abi.androidArm64 ||
          abi == Abi.linuxArm ||
          abi == Abi.linuxArm64;
      return 0x2 | (arm ? 0x8000 : 0x20000) | 0x800 | 0x80000;
    }
    if (Platform.isMacOS || Platform.isIOS) {
      return 0x2 | 0x100 | 0x4 | 0x1000000;
    }
    throw UnsupportedError('Private resume locks unavailable on this platform');
  }

  static _PosixLease? tryAcquire(File file) {
    final path = file.path.toNativeUtf8();
    try {
      final flock = _flock;
      final close = _close;
      final fd = _open(path, _openFlags());
      if (fd < 0) {
        throw const FileSystemException('Unable to open private resume lock');
      }
      // LOCK_EX | LOCK_NB. No waits or long native calls on the UI isolate.
      if (flock(fd, 2 | 4) != 0) {
        close(fd);
        return null;
      }
      return _PosixLease(fd);
    } finally {
      calloc.free(path);
    }
  }

  @override
  Future<void> close() async {
    final fd=_fd;
    _fd=null;
    // Never retry close against a possibly recycled descriptor.
    if (fd!=null && _close(fd) != 0) throw const FileSystemException('Unable to close private resume lock');
  }
}

Future<_Lease?> _tryLease(File file) async {
  if (await _ordinaryStat(file) == null) {
    // Concurrent creators of the stable root gate may race; File.create does
    // not truncate a file that already exists.
    await file.create();
  }
  if (await _ordinaryStat(file) == null) {
    throw const FileSystemException('Private resume lock disappeared');
  }
  if (Platform.isWindows) {
    final handle = await file.open(mode: FileMode.append);
    try {
      await handle.lock(FileLock.exclusive);
    } on FileSystemException {
      await handle.close();
      return null;
    }
    try {
      if (await _ordinaryStat(file) == null) {
        throw const FileSystemException('Private resume lock disappeared');
      }
      return _WindowsLease(handle);
    } catch (_) {
      await handle.close();
      rethrow;
    }
  }
  return _PosixLease.tryAcquire(file);
}

Future<_Lease?> _gate(Directory root, {required bool wait}) async {
  final file = File(_path(root, _gateName));
  final attempts = wait ? 200 : 1;
  for (var i = 0; i < attempts; i++) {
    final lease = await _tryLease(file);
    if (lease != null) return lease;
    if (i + 1 < attempts) {
      await Future<void>.delayed(const Duration(milliseconds: 10));
    }
  }
  return null;
}

class _Entry {
  final String key;
  final int bytes;
  final DateTime modified;
  final bool hasPayload;
  const _Entry(this.key, this.bytes, this.modified, this.hasPayload);

  bool samePayload(_Entry other) =>
      key == other.key &&
      bytes == other.bytes &&
      modified == other.modified &&
      hasPayload == other.hasPayload;
}

Future<_Entry?> _snapshot(Directory root, String key) async {
  var bytes = 0;
  DateTime? lastModified;
  for (final ext in _payloadExtensions) {
    final stat = await _ordinaryStat(File(_path(root, '$key.$ext')));
    if (stat == null) continue;
    bytes += stat.size;
    if (lastModified == null || stat.modified.isAfter(lastModified)) {
      lastModified = stat.modified;
    }
  }
  final lock = await _ordinaryStat(File(_path(root, '$key.lock')));
  final modified = lastModified ?? lock?.modified;
  if (modified == null) return null;
  return _Entry(key, bytes, modified, lastModified != null);
}

bool _expired(DateTime now, DateTime modified, Duration ttl) =>
    now.difference(modified) >= ttl;

Future<bool> _evict(
  Directory root,
  _Entry before,
  DateTime now,
  Duration ttl,
  bool pressure,
) async {
  final gate = await _gate(root, wait: false);
  if (gate == null) return false;
  _Lease? lease;
  final lock = File(_path(root, '${before.key}.lock'));
  try {
    lease = await _tryLease(lock);
    if (lease == null) return false;
    final current = await _snapshot(root, before.key);
    if (current == null) return false;
    // Scan and eviction are separate; the active downloader may have changed
    // this entry. Re-read under its lock; never remove a changed partial.
    if (current.hasPayload) {
      if (!current.samePayload(before) ||
          (!_expired(now, current.modified, ttl) && !pressure)) {
        return false;
      }
      for (final ext in _payloadExtensions) {
        final file = File(_path(root, '${before.key}.$ext'));
        if (await _ordinaryStat(file) != null) await file.delete();
      }
    }
    // No active or waiting opener can hold the removed inode: acquiring a
    // key lease always occurs under this gate, and we obtained exclusive key
    // ownership without waiting. Close the key BEFORE unlink on Windows too.
    await lease.close();
    lease = null;
    if (await _ordinaryStat(lock) != null) await lock.delete();
    return true;
  } finally {
    try {
      await lease?.close();
    } finally {
      await gate.close();
    }
  }
}

/// A dedicated archive-resume lease. Root gate is held only while acquiring
/// or removing a key lock; large downloads keep just their own key lease.
class ArchiveResumeLease {
  final Directory root;
  final String key;
  _Lease? _lease;

  ArchiveResumeLease._(this.root, this.key, this._lease);

  File get partial => File(_path(root, '$key.part'));
  File get manifest => File(_path(root, '$key.json'));
  File get newManifest => File(_path(root, '$key.json.tmp'));
  File get _lockFile => File(_path(root, '$key.lock'));

  static Future<ArchiveResumeLease> acquire(
    Directory directory,
    String key, {
    bool maintain = true,
  }) async {
    if (!_keyName.hasMatch(key)) {
      throw const FormatException('Invalid private resume key');
    }
    final root = (await _canonicalRoot(directory, create: true))!;
    if (maintain) {
      try {
        await prune(root);
      } catch (_) {
        // Housekeeping is best effort, but lock acquisition is mandatory.
      }
    }
    final gate = await _gate(root, wait: true);
    if (gate == null) throw StateError('Resume cache maintenance temporarily busy');
    _Lease? keyLease;
    try {
      keyLease = await _tryLease(File(_path(root, '$key.lock')));
      if (keyLease == null) throw StateError('此文件正在下载');
      final lease = ArchiveResumeLease._(root, key, keyLease);
      await lease.checkPayloadFiles();
      // Ownership moves to the returned lease.
      keyLease = null;
      return lease;
    } finally {
      try {
        await keyLease?.close();
      } finally {
        await gate.close();
      }
    }
  }

  Future<void> checkPayloadFiles() async {
    for (final file in [partial, manifest, newManifest]) {
      await _ordinaryStat(file);
    }
  }

  Future<void> discard() async {
    for (final file in [partial, manifest, newManifest]) {
      if (await _ordinaryStat(file) != null) await file.delete();
    }
  }

  Future<void> release({bool requireClose=false}) async {
    final lease = _lease;
    if (lease == null) return;
    _lease = null;
    _Lease? gate;
    var released = false;
    try {
      // Never wait for gate while holding a data lease; if busy, closing our
      // key handle without unlinking is safe and next sweep will reclaim it.
      gate = await _gate(root, wait: false);
      if (gate == null) return;
      final state = await _snapshot(root, key);
      if (state == null || !state.hasPayload) {
        // Set before closing: on POSIX a failed close must not be retried
        // against the same fd (the OS may already have recycled it).
        released = true;
        await lease.close();
        if (await _ordinaryStat(_lockFile) != null) await _lockFile.delete();
      }
    } catch (_) {
      if (requireClose && released) rethrow;
      // Housekeeping errors don't change a normal transfer result.
    } finally {
      try {
        if (!released) await lease.close();
      } catch (_) {
        if(requireClose) rethrow;
      } finally {
        try {
          await gate?.close();
        } catch (_) {
          if(requireClose) rethrow;
        }
      }
    }
  }

  /// A soft byte/count budget applies to recognized cache data. Active
  /// downloads may cause the cache to temporarily exceed the budget.
  /// Active downloads and unsafe/unknown files are never deleted. The scan
  /// reads filesystem metadata, never file content, credentials, or paths
  /// outside the dedicated cache root. Re-run at startup/resume/download.
  static Future<void> prune(
    Directory directory, {
    Duration ttl = archiveResumeTtl,
    int maxBytes = archiveResumeMaxBytes,
    int maxEntries = archiveResumeMaxEntries,
    DateTime? now,
  }) async {
    if (ttl.isNegative || maxBytes < 0 || maxEntries < 0) {
      throw ArgumentError('Invalid resume cache policy');
    }
    final root = await _canonicalRoot(directory, create: false);
    if (root == null) return;
    final clock = now ?? DateTime.now();
    final keys = <String>{};
    await for (final entity in root.list(followLinks: false)) {
      final filename = entity.path.split(Platform.pathSeparator).last;
      final match = _scopeName.firstMatch(filename);
      if (match != null) keys.add(match.group(1)!);
    }
    final entries = <_Entry>[];
    var bytes = 0;
    var count = 0;
    for (final key in keys) {
      try {
        final entry = await _snapshot(root, key);
        if (entry == null) continue;
        entries.add(entry);
        bytes += entry.bytes;
        if (entry.hasPayload) count++;
      } on FileSystemException {
        // Do not inspect or remove malformed or concurrently disappearing files.
      }
    }
    entries.sort((a, b) {
      final byAge = a.modified.compareTo(b.modified);
      return byAge != 0 ? byAge : a.key.compareTo(b.key);
    });
    for (final entry in entries) {
      final pressure = bytes > maxBytes || count > maxEntries;
      if (entry.hasPayload && !_expired(clock, entry.modified, ttl) && !pressure) {
        continue;
      }
      try {
        if (await _evict(root, entry, clock, ttl, pressure)) {
          bytes -= entry.bytes;
          if (entry.hasPayload) count--;
        }
      } catch (_) {
        // One busy/unwritable/malformed entry cannot block other reclamation.
      }
    }
  }
}
