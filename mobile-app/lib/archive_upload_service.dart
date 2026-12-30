import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:crypto/crypto.dart';
import 'package:http/http.dart' as http;

import 'api_client.dart' show isValidAccessToken, validateArchiveSettings;
import 'models.dart' show QuotaStatus;

const archiveUploadChunkBytes = 4 * 1024 * 1024;
const archiveUploadMaxBytes = 10 * 1024 * 1024 * 1024;
const _responseLimit = 64 * 1024;
const _hashBuffer = 64 * 1024;
final _digestPattern = RegExp(r'^[0-9a-f]{64}$');
final _resumeFingerprintPattern = RegExp(r'^v1:([0-9a-f]{64}):([0-9a-f]{64})$');

enum ArchiveUploadFailureKind {
  invalidTarget,
  invalidSource,
  sourceChanged,
  resumeScopeChanged,
  authorization,
  conflict,
  quota,
  integrity,
  network,
  busy,
  protocol,
  unavailable,
  cancelled,
  commitUnknown,
}

enum ArchiveUploadCleanup { noSession, discarded, notFound, unconfirmed }

/// Deliberately contains no URL, token, owner, raw response, or local path.
/// A lost finish response is NOT proof that the remote file wasn't published.
class ArchiveUploadFailure implements Exception {
  final ArchiveUploadFailureKind kind;
  final int? httpStatus;
  final bool mayHaveCommitted;
  final ArchiveUploadCleanup? cleanup;

  const ArchiveUploadFailure(
    this.kind, {
    this.httpStatus,
    this.mayHaveCommitted = false,
    this.cleanup,
  });

  String get message {
    final detail = switch (kind) {
      ArchiveUploadFailureKind.invalidTarget => '存档目标或文件名无效',
      ArchiveUploadFailureKind.invalidSource => '请选择应用私有暂存中的有效上传文件',
      ArchiveUploadFailureKind.sourceChanged => '本地暂存文件已变更，请重新选择',
      ArchiveUploadFailureKind.resumeScopeChanged => '原上传任务的目标、凭据或内容已变化，请重新确认',
      ArchiveUploadFailureKind.authorization => '存档设备授权失效或无读取及上传权限',
      ArchiveUploadFailureKind.conflict => '远端文件已有其他内容或版本已变化，请另选名称',
      ArchiveUploadFailureKind.quota => '存档或历史空间不足，未确认新文件',
      ArchiveUploadFailureKind.integrity => '上传完整性校验失败',
      ArchiveUploadFailureKind.network => '网络中断或超时，可重试同一上传任务',
      ArchiveUploadFailureKind.busy => '服务器或同一目标的上传任务正忙，请稍后重试',
      ArchiveUploadFailureKind.protocol => '存档服务器返回的上传响应无效',
      ArchiveUploadFailureKind.unavailable => '当前存档上传服务不可用',
      ArchiveUploadFailureKind.cancelled => '上传已停止',
      ArchiveUploadFailureKind.commitUnknown => '远端提交结果尚未确认',
    };
    final cleanupNote =
        cleanup == ArchiveUploadCleanup.unconfirmed ? '；服务器暂存清理未确认' : '';
    final uncertainty =
        mayHaveCommitted ? '；文件可能已在远端提交，请刷新或重试同一任务核对，不要删除远端文件' : '';
    return '$detail$cleanupNote$uncertainty';
  }

  @override
  String toString() => message;
}

enum ArchiveUploadPhase {
  starting,
  uploading,
  verifying,
  reconciling,
  complete,
}

/// Acknowledged bytes come ONLY from a validated server receipt. They are
/// not an assertion of publication until phase==complete.
class ArchiveUploadProgress {
  final int acknowledgedBytes;
  final int totalBytes;
  final int resumedBytes;
  final ArchiveUploadPhase phase;

  const ArchiveUploadProgress(
    this.acknowledgedBytes,
    this.totalBytes,
    this.resumedBytes,
    this.phase,
  );
}

/// One-shot cancellation. Closing the active HTTP client interrupts HTTP
/// requests/response reads; local hashing checks between bounded reads.
class ArchiveUploadCancellation {
  bool _cancelled = false;
  final Set<void Function()> _listeners = {};

  bool get isCancelled => _cancelled;

  void cancel() {
    if (_cancelled) return;
    _cancelled = true;
    for (final listener in _listeners.toList()) {
      try {
        listener();
      } catch (_) {
        // Cancellation observers must never prevent stopping the request.
      }
    }
    _listeners.clear();
  }

  void _check() {
    if (_cancelled) {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.cancelled);
    }
  }

  void Function() _subscribe(void Function() listener) {
    if (_cancelled) {
      listener();
    } else {
      _listeners.add(listener);
    }
    return () => _listeners.remove(listener);
  }
}

class ArchiveUploadReceipt {
  final int sizeBytes;
  final String sha256;
  final int resumedBytes;

  /// A repeated start can prove identical bytes already committed, without
  /// a new quota receipt. Refresh quota through the existing archive API.
  final QuotaStatus? quota;
  final bool confirmedByStart;

  const ArchiveUploadReceipt({
    required this.sizeBytes,
    required this.sha256,
    required this.resumedBytes,
    required this.quota,
    required this.confirmedByStart,
  });
}

class ArchiveUploadCancelResult {
  final ArchiveUploadCleanup cleanup;
  final bool mayHaveCommitted;
  const ArchiveUploadCancelResult(this.cleanup, this.mayHaveCommitted);
}

/// Created only after an explicit independent upload grant and full local
/// hash. The caller owns the staged file and must keep it immutable and
/// private until success, final cancellation or explicit discard. This
/// helper never deletes local files and never sends the file elsewhere.
/// Retain this job for in-process retry/cancel; no token or URL in progress.
class ArchiveUploadJob {
  final File _source;
  final String _credentialKey;
  final String _targetKey;
  final String _leaseKey;
  final String _owner;
  final String relativePath;
  final int sizeBytes;
  final String sha256;
  String? _sessionId;
  bool _startMayHaveAllocated = false;
  bool _finishMayHaveCommitted = false;
  bool _running = false;
  bool _cancelled = false;
  ArchiveUploadReceipt? _receipt;

  /// An opaque commitment to this exact target+credential+owner+path+bytes.
  /// A future durable job store may retain it only in app-private storage and
  /// supply it on re-prepare after process restart. No token or URL is exposed.
  // Separate pre-network binding from the full identity+content commitment.
  // Neither digest is authority; GET session and server ACL are always used.
  String get resumeFingerprint {
    final full = _sha256Digest([
      'archive-upload-job/v1',
      _targetKey,
      relativePath,
      sizeBytes,
      sha256,
    ]);
    return 'v1:$_credentialKey:$full';
  }

  ArchiveUploadJob._(
    this._source,
    this._credentialKey,
    this._targetKey,
    this._leaseKey,
    this._owner,
    this.relativePath,
    this.sizeBytes,
    this.sha256,
  );
}

String _sha256Digest(List<Object> values) =>
    sha256.convert(utf8.encode(jsonEncode(values))).toString();

class _DigestSink implements Sink<Digest> {
  Digest? value;
  @override
  void add(Digest data) => value = data;
  @override
  void close() {}
}

/// Match SharedSandbox's portable relative-path policy before issuing a
/// request. The Rust server remains the authoritative filesystem boundary.
bool validArchiveUploadPath(String path) {
  if (path.isEmpty || utf8.encode(path).length > 4096) return false;
  final segments = path.split('/');
  if (segments.length > 128) return false;
  final reserved = RegExp(
    r'^(CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|COM[1-9¹²³]|LPT[1-9¹²³])$',
  );
  final unsafe = RegExp(r'[\\:<>"|?*\x00-\x1f\x7f-\x9f]');
  for (final name in segments) {
    if (name.isEmpty ||
        name == '.' ||
        name == '..' ||
        utf8.encode(name).length > 255 ||
        name.endsWith('.') ||
        name.endsWith(' ') ||
        unsafe.hasMatch(name) ||
        name.toLowerCase().startsWith('.p2p-stage-') ||
        reserved.hasMatch(name.split('.').first.trimRight().toUpperCase())) {
      return false;
    }
  }
  return true;
}

class _ProgressReceipt {
  final String id;
  final int offset;
  final bool completed;
  const _ProgressReceipt(this.id, this.offset, this.completed);

  factory _ProgressReceipt.parse(
    Map<String, dynamic> json,
    int size, {
    String? expectedId,
    int? expectedOffset,
  }) {
    final id = json['id'];
    final offset = json['offset'];
    final total = json['size_bytes'];
    final completed = json['completed'];
    if (id is! String ||
        id.length != 64 ||
        !_digestPattern.hasMatch(id) ||
        offset is! int ||
        offset < 0 ||
        offset > size ||
        total is! int ||
        total != size ||
        completed is! bool ||
        (completed && offset != size) ||
        (expectedId != null && id != expectedId) ||
        (expectedOffset != null && (offset != expectedOffset || completed))) {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.protocol);
    }
    return _ProgressReceipt(id, offset, completed);
  }
}

class _Reply {
  final int status;
  final Map<String, dynamic>? json;
  const _Reply(this.status, this.json);
}

/// Verified, guarded, resumable archive-upload client. No single-request
/// upload fallback, no baseline overwrites, no redirects, no admin token,
/// no P2P or secondary destination. A UI must explicitly confirm one target
/// before calling prepareUpload; a source must already be safely imported into
/// the dedicated app-private archive-upload root by that UI.
class ArchiveUploadService {
  final String _url;
  final String _token;
  final Duration verifyTimeout;
  final Duration chunkTimeout;
  final Duration sessionTimeout;
  static final Set<String> _activeTargets = {};

  ArchiveUploadService({
    required String baseUrl,
    required String authToken,
    this.verifyTimeout = const Duration(minutes: 30),
    this.chunkTimeout = const Duration(seconds: 120),
    this.sessionTimeout = const Duration(seconds: 10),
  }) : _url = baseUrl.replaceAll(RegExp(r'/+$'), ''),
       _token = authToken {
    try {
      validateArchiveSettings(_url, _token);
    } on FormatException {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.invalidTarget);
    }
  }

  String get _credentialKey =>
      _sha256Digest(['archive-upload-credential/v1', _url, _token]);

  String _targetKey(String owner) =>
      _sha256Digest(['archive-upload-owner/v1', _credentialKey, owner]);

  // Serialize requests to the same path, including across service instances
  // in this isolate. Server leases and exact receipts remain authoritative.
  String _leaseKey(String path) =>
      sha256.convert(utf8.encode(jsonEncode([_url, path]))).toString();

  Future<String> _verifyOwner(
    ArchiveUploadCancellation? cancellation, {
    String? expectedOwner,
  }) async {
    final reply = await _request(
      'GET',
      '/api/session',
      timeout: sessionTimeout,
      cancellation: cancellation,
    );
    final body = reply.json!;
    final owner = body['device_id'];
    final permissions = body['permissions'];
    // Server issues device IDs from the same random-access format as tokens.
    // Do not accept an administrator, write-only or stale/changed owner.
    if (body['admin'] != false ||
        owner is! String ||
        !isValidAccessToken(owner) ||
        permissions is! Map<String, dynamic> ||
        permissions['read'] != true ||
        permissions['upload'] != true ||
        (expectedOwner != null && expectedOwner != owner)) {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.authorization);
    }
    return owner;
  }

  void _checkTarget(ArchiveUploadJob job) {
    if (_targetKey(job._owner) != job._targetKey) {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.authorization);
    }
  }

  /// The caller supplies an app-private, already imported snapshot. Construct
  /// the dedicated archive-upload root from the app's trusted private storage
  /// directory (not public Downloads). We check the dedicated root name,
  /// existence and canonical containment; folder naming alone cannot prove
  /// OS-private storage. Staging lifetime/size across jobs is managed by the
  /// caller. For process-restart resume, pass the privately saved fingerprint
  /// returned by the original confirmation; never silently rebind a job.
  Future<ArchiveUploadJob> prepareUpload({
    required File stagedFile,
    required Directory uploadRoot,
    required String relativePath,
    String? expectedResumeFingerprint,
    ArchiveUploadCancellation? cancellation,
  }) async {
    cancellation?._check();
    if (expectedResumeFingerprint != null) {
      final shape = _resumeFingerprintPattern.firstMatch(
        expectedResumeFingerprint,
      );
      // Refuse wrong URL/credential before even sending GET /api/session.
      // Reconstructing a task cannot leak its old bearer to a changed host.
      if (expectedResumeFingerprint.length != 132 ||
          shape == null ||
          shape.end != expectedResumeFingerprint.length ||
          shape.group(1) != _credentialKey) {
        throw const ArchiveUploadFailure(
          ArchiveUploadFailureKind.resumeScopeChanged,
        );
      }
    }
    if (!validArchiveUploadPath(relativePath)) {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.invalidTarget);
    }
    final owner = await _verifyOwner(cancellation);
    final source = await _privateSource(uploadRoot, stagedFile);
    RandomAccessFile? handle;
    try {
      handle = await source.open();
      final size = await handle.length();
      if (size < 0 || size > archiveUploadMaxBytes) {
        throw const ArchiveUploadFailure(ArchiveUploadFailureKind.quota);
      }
      final digest = await _hashFile(handle, size, cancellation);
      final job = ArchiveUploadJob._(
        source,
        _credentialKey,
        _targetKey(owner),
        _leaseKey(relativePath),
        owner,
        relativePath,
        size,
        digest,
      );
      if (expectedResumeFingerprint != null) {
        if (job.resumeFingerprint != expectedResumeFingerprint) {
          throw const ArchiveUploadFailure(
            ArchiveUploadFailureKind.resumeScopeChanged,
          );
        }
        // A process restart loses in-memory receipts and phase. The earlier
        // job might have allocated staging or submitted finish; do not claim
        // no remote work happened merely because the local session ID is gone.
        job._startMayHaveAllocated = true;
        job._finishMayHaveCommitted = true;
      }
      return job;
    } on FileSystemException {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.invalidSource);
    } finally {
      try {
        await handle?.close();
      } on FileSystemException {
        // Read-only handle cleanup cannot convert a valid receipt into a write.
      }
    }
  }

  static Future<File> _privateSource(Directory root, File file) async {
    try {
      final segments = root.uri.pathSegments.where((part) => part.isNotEmpty);
      if (!root.isAbsolute ||
          !file.isAbsolute ||
          segments.isEmpty ||
          segments.last != 'archive-upload' ||
          await FileSystemEntity.type(root.path, followLinks: false) !=
              FileSystemEntityType.directory ||
          await FileSystemEntity.type(file.path, followLinks: false) !=
              FileSystemEntityType.file) {
        throw const ArchiveUploadFailure(
          ArchiveUploadFailureKind.invalidSource,
        );
      }
      final rootPath = await root.resolveSymbolicLinks();
      final path = await file.resolveSymbolicLinks();
      final prefix = '$rootPath${Platform.pathSeparator}';
      // Dedicated root is not a symlink; an imported file or any intermediate
      // link must not point outside it. No caller-supplied path in errors.
      if (!path.startsWith(prefix) || path == rootPath) {
        throw const ArchiveUploadFailure(
          ArchiveUploadFailureKind.invalidSource,
        );
      }
      return File(path);
    } on FileSystemException {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.invalidSource);
    }
  }

  static Future<Uint8List> _readExact(
    RandomAccessFile file,
    int count,
    ArchiveUploadCancellation? cancellation,
  ) async {
    final bytes = Uint8List(count);
    var offset = 0;
    while (offset < count) {
      cancellation?._check();
      final read = await file.readInto(bytes, offset, count);
      if (read <= 0) {
        throw const ArchiveUploadFailure(
          ArchiveUploadFailureKind.sourceChanged,
        );
      }
      offset += read;
    }
    cancellation?._check();
    return bytes;
  }

  static Future<String> _hashFile(
    RandomAccessFile file,
    int size,
    ArchiveUploadCancellation? cancellation,
  ) async {
    cancellation?._check();
    if (await file.length() != size) {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.sourceChanged);
    }
    await file.setPosition(0);
    final sink = _DigestSink();
    final digest = sha256.startChunkedConversion(sink);
    var remaining = size;
    while (remaining > 0) {
      final count = remaining < _hashBuffer ? remaining : _hashBuffer;
      digest.add(await _readExact(file, count, cancellation));
      remaining -= count;
    }
    digest.close();
    cancellation?._check();
    if (await file.length() != size) {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.sourceChanged);
    }
    return sink.value!.toString();
  }

  Future<_ProgressReceipt> _start(
    ArchiveUploadJob job,
    ArchiveUploadCancellation? cancellation,
  ) async {
    cancellation?._check();
    final priorStartUncertainty = job._startMayHaveAllocated;
    job._startMayHaveAllocated = true;
    try {
      final response = await _request(
        'POST',
        '/api/files/upload-resume/start',
        body: utf8.encode(
          jsonEncode({
            'path': job.relativePath,
            'size_bytes': job.sizeBytes,
            'sha256': job.sha256,
            'guarded': true,
            'base_sha256': null,
          }),
        ),
        jsonBody: true,
        timeout: verifyTimeout,
        cancellation: cancellation,
      );
      final progress = _ProgressReceipt.parse(response.json!, job.sizeBytes);
      job._sessionId = progress.completed ? null : progress.id;
      job._startMayHaveAllocated = false;
      return progress;
    } on ArchiveUploadFailure catch (error) {
      // No unknown stage from a definitive request/authorization/conflict
      // rejection itself; still preserve uncertainty from any older attempt.
      if ({400, 401, 403, 409, 416, 422, 507}.contains(error.httpStatus)) {
        job._startMayHaveAllocated = priorStartUncertainty;
      }
      rethrow;
    }
  }

  Future<_ProgressReceipt> _chunk(
    ArchiveUploadJob job,
    String id,
    int offset,
    Uint8List bytes,
    ArchiveUploadCancellation? cancellation,
  ) async {
    final response = await _request(
      'POST',
      '/api/files/upload-resume/chunk/$id?offset=$offset',
      body: bytes,
      extraHeaders: {'X-P2P-SHA256': sha256.convert(bytes).toString()},
      timeout: chunkTimeout,
      cancellation: cancellation,
    );
    return _ProgressReceipt.parse(
      response.json!,
      job.sizeBytes,
      expectedId: id,
      expectedOffset: offset + bytes.length,
    );
  }

  Future<QuotaStatus> _finish(
    ArchiveUploadJob job,
    String id,
    ArchiveUploadCancellation? cancellation,
  ) async {
    final response = await _request(
      'POST',
      '/api/files/upload-resume/finish/$id',
      timeout: verifyTimeout,
      cancellation: cancellation,
    );
    final body = response.json!;
    final used = body['used_bytes'];
    final limit = body['limit_bytes'];
    final warning = body['warning_reached'];
    final full = body['is_full'];
    if (used is! int ||
        limit is! int ||
        used < job.sizeBytes ||
        limit < used ||
        limit <= 0 ||
        warning is! bool ||
        full is! bool ||
        full != (used == limit) ||
        warning != ((used / limit) >= 0.90)) {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.protocol);
    }
    return QuotaStatus.fromJson(body);
  }

  /// Upload/retry EXACTLY the previously prepared source and target. A
  /// previous successful receipt is returned without another network write.
  /// An interrupted chunk leaves only server-private resumable staging.
  Future<ArchiveUploadReceipt> upload(
    ArchiveUploadJob job, {
    ArchiveUploadCancellation? cancellation,
    void Function(ArchiveUploadProgress)? onProgress,
  }) async {
    _checkTarget(job);
    if (job._receipt != null) return job._receipt!;
    if (job._cancelled) {
      throw ArchiveUploadFailure(
        ArchiveUploadFailureKind.cancelled,
        mayHaveCommitted: job._finishMayHaveCommitted,
      );
    }
    if (job._running || !_activeTargets.add(job._leaseKey)) {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.busy);
    }
    job._running = true;
    RandomAccessFile? file;
    void report(int bytes, int resumed, ArchiveUploadPhase phase) {
      try {
        onProgress?.call(
          ArchiveUploadProgress(bytes, job.sizeBytes, resumed, phase),
        );
      } catch (_) {
        // Reporting is observational; never reinterpret a remote result.
      }
    }

    ArchiveUploadReceipt complete(
      int resumed,
      QuotaStatus? quota,
      bool byStart,
    ) {
      final result = ArchiveUploadReceipt(
        sizeBytes: job.sizeBytes,
        sha256: job.sha256,
        resumedBytes: resumed,
        quota: quota,
        confirmedByStart: byStart,
      );
      job._receipt = result;
      job._sessionId = null;
      job._finishMayHaveCommitted = true;
      report(job.sizeBytes, resumed, ArchiveUploadPhase.complete);
      return result;
    }

    try {
      cancellation?._check();
      await _verifyOwner(cancellation, expectedOwner: job._owner);
      if (await FileSystemEntity.type(job._source.path, followLinks: false) !=
              FileSystemEntityType.file ||
          await job._source.resolveSymbolicLinks() != job._source.path) {
        throw const ArchiveUploadFailure(
          ArchiveUploadFailureKind.sourceChanged,
        );
      }
      file = await job._source.open();
      if (await file.length() != job.sizeBytes) {
        throw const ArchiveUploadFailure(
          ArchiveUploadFailureKind.sourceChanged,
        );
      }
      report(0, 0, ArchiveUploadPhase.starting);
      final started = await _start(job, cancellation);
      final resumed = started.offset;
      if (started.completed) {
        // Even a valid same-content server receipt cannot stand for a
        // changed local source. Verify this opened handle before success.
        job._finishMayHaveCommitted = true;
        report(resumed, resumed, ArchiveUploadPhase.verifying);
        if (await _hashFile(file, job.sizeBytes, cancellation) != job.sha256) {
          throw const ArchiveUploadFailure(
            ArchiveUploadFailureKind.sourceChanged,
          );
        }
        return complete(resumed, null, true);
      }

      final sink = _DigestSink();
      final hash = sha256.startChunkedConversion(sink);
      var offset = 0;
      report(resumed, resumed, ArchiveUploadPhase.uploading);
      // Re-read/hash the skipped prefix of the same open file, so source
      // changes never allow finishing a mixed old/new staged upload.
      while (offset < resumed) {
        final remain = resumed - offset;
        final count = remain < _hashBuffer ? remain : _hashBuffer;
        hash.add(await _readExact(file, count, cancellation));
        offset += count;
      }
      while (offset < job.sizeBytes) {
        final remain = job.sizeBytes - offset;
        final count =
            remain < archiveUploadChunkBytes ? remain : archiveUploadChunkBytes;
        final bytes = await _readExact(file, count, cancellation);
        hash.add(bytes);
        final next = await _chunk(job, started.id, offset, bytes, cancellation);
        offset = next.offset;
        report(offset, resumed, ArchiveUploadPhase.uploading);
      }
      hash.close();
      cancellation?._check();
      if (await file.length() != job.sizeBytes ||
          sink.value!.toString() != job.sha256) {
        throw const ArchiveUploadFailure(
          ArchiveUploadFailureKind.sourceChanged,
        );
      }
      report(offset, resumed, ArchiveUploadPhase.verifying);
      cancellation?._check();
      final priorUncertainty = job._finishMayHaveCommitted;
      job._finishMayHaveCommitted = true;
      try {
        final quota = await _finish(job, started.id, cancellation);
        // A cancellation arriving AFTER a fully validated success receipt
        // cannot retroactively turn a committed file into a cancelled one.
        return complete(resumed, quota, false);
      } on ArchiveUploadFailure catch (error) {
        if (cancellation?.isCancelled == true ||
            error.kind == ArchiveUploadFailureKind.cancelled) {
          rethrow;
        }
        // These status codes are authoritative pre-publication failures of
        // the current server contract. A prior uncertain finish remains so.
        if ({400, 401, 403, 409, 416, 422, 507}.contains(error.httpStatus)) {
          job._finishMayHaveCommitted = priorUncertainty;
          rethrow;
        }
        // The request may have committed despite loss/malformed receipt.
        // At most ONE identical guarded start (no chunks or finish) checks
        // remotely verified same bytes; never auto-create a new overwrite.
        report(offset, resumed, ArchiveUploadPhase.reconciling);
        try {
          await _verifyOwner(cancellation, expectedOwner: job._owner);
          final reconciled = await _start(job, cancellation);
          if (reconciled.completed) return complete(resumed, null, true);
        } on ArchiveUploadFailure catch (reconciliationError) {
          if (cancellation?.isCancelled == true ||
              reconciliationError.kind == ArchiveUploadFailureKind.cancelled) {
            rethrow;
          }
          // Preserve a useful failure category but retain commit ambiguity.
          throw ArchiveUploadFailure(
            reconciliationError.kind,
            httpStatus: reconciliationError.httpStatus,
            mayHaveCommitted: true,
          );
        }
        throw const ArchiveUploadFailure(
          ArchiveUploadFailureKind.commitUnknown,
          mayHaveCommitted: true,
        );
      }
    } on FileSystemException {
      final cancelled = cancellation?.isCancelled == true;
      if (cancelled) job._cancelled = true;
      final cleanup = await _cancelSession(job);
      throw ArchiveUploadFailure(
        cancelled
            ? ArchiveUploadFailureKind.cancelled
            : ArchiveUploadFailureKind.sourceChanged,
        cleanup: cleanup,
        mayHaveCommitted: job._finishMayHaveCommitted,
      );
    } on ArchiveUploadFailure catch (error) {
      if (error.kind == ArchiveUploadFailureKind.cancelled ||
          cancellation?.isCancelled == true) {
        job._cancelled = true;
        final cleanup = await _cancelSession(job);
        throw ArchiveUploadFailure(
          ArchiveUploadFailureKind.cancelled,
          cleanup: cleanup,
          mayHaveCommitted: job._finishMayHaveCommitted,
        );
      }
      if (error.kind == ArchiveUploadFailureKind.sourceChanged) {
        // Abandon the wrong source's private server stage; never remote
        // DELETE /api/files. If a finish was already uncertain, say so.
        final cleanup = await _cancelSession(job);
        throw ArchiveUploadFailure(
          error.kind,
          cleanup: cleanup,
          mayHaveCommitted: job._finishMayHaveCommitted,
        );
      }
      throw ArchiveUploadFailure(
        error.kind,
        httpStatus: error.httpStatus,
        cleanup: error.cleanup,
        mayHaveCommitted: error.mayHaveCommitted || job._finishMayHaveCommitted,
      );
    } finally {
      try {
        await file?.close();
      } on FileSystemException {
        // No remote mutation, and do not hide a verified receipt.
      }
      job._running = false;
      _activeTargets.remove(job._leaseKey);
    }
  }

  /// Cancel a stopped/interrupted task. Active jobs must use their one-shot
  /// cancellation token first. This endpoint ONLY discards private staging;
  /// even when a lost finish may have committed, it never deletes that file.
  Future<ArchiveUploadCancelResult> cancelPending(ArchiveUploadJob job) async {
    _checkTarget(job);
    if (job._running || !_activeTargets.add(job._leaseKey)) {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.busy);
    }
    try {
      job._cancelled = true;
      final cleanup = await _cancelSession(job);
      return ArchiveUploadCancelResult(cleanup, job._finishMayHaveCommitted);
    } finally {
      _activeTargets.remove(job._leaseKey);
    }
  }

  Future<ArchiveUploadCleanup> _cancelSession(ArchiveUploadJob job) async {
    final id = job._sessionId;
    if (job._receipt != null) return ArchiveUploadCleanup.noSession;
    if (id == null) {
      // Lost start response could have allocated an unknown session. Don't
      // send another start to find it (would itself be a mutation).
      return job._startMayHaveAllocated
          ? ArchiveUploadCleanup.unconfirmed
          : ArchiveUploadCleanup.noSession;
    }
    try {
      await _verifyOwner(null, expectedOwner: job._owner);
      final response = await _request(
        'DELETE',
        '/api/upload-resume/$id',
        timeout: sessionTimeout,
        expectJson: false,
      );
      job._sessionId = null;
      if (job._startMayHaveAllocated) return ArchiveUploadCleanup.unconfirmed;
      return response.status == 204
          ? ArchiveUploadCleanup.discarded
          : ArchiveUploadCleanup.notFound;
    } on ArchiveUploadFailure {
      // Busy/unavailable/revoked: never claim cleanup. A later explicit
      // cancel can retry known own session; otherwise server TTL is 7 days.
      return ArchiveUploadCleanup.unconfirmed;
    }
  }

  static ArchiveUploadFailure _status(int status) =>
      ArchiveUploadFailure(switch (status) {
        401 || 403 => ArchiveUploadFailureKind.authorization,
        409 || 416 => ArchiveUploadFailureKind.conflict,
        507 => ArchiveUploadFailureKind.quota,
        422 => ArchiveUploadFailureKind.integrity,
        429 || 503 => ArchiveUploadFailureKind.busy,
        408 || 502 || 504 => ArchiveUploadFailureKind.network,
        400 || >= 300 && < 400 => ArchiveUploadFailureKind.protocol,
        _ => ArchiveUploadFailureKind.unavailable,
      }, httpStatus: status);

  Future<_Reply> _request(
    String method,
    String path, {
    List<int>? body,
    bool jsonBody = false,
    Map<String, String> extraHeaders = const {},
    required Duration timeout,
    bool expectJson = true,
    ArchiveUploadCancellation? cancellation,
  }) async {
    cancellation?._check();
    final client = http.Client();
    final unsubscribe = cancellation?._subscribe(client.close);
    try {
      cancellation?._check();
      final request =
          http.Request(method, Uri.parse('$_url$path'))
            ..followRedirects = false
            ..headers.addAll({
              'Authorization': 'Bearer $_token',
              ...extraHeaders,
            });
      if (body != null) {
        request.bodyBytes = body;
        if (jsonBody) request.headers['Content-Type'] = 'application/json';
        // Request.contentLength is derived from the exact byte array; IOClient
        // sends it as Content-Length, never an unbounded chunked request.
      }
      final timer = Stopwatch()..start();
      final response = await client.send(request).timeout(timeout);
      cancellation?._check();
      final status = response.statusCode;
      if (!expectJson) {
        if (status != 204 && status != 404) throw _status(status);
        return _Reply(status, null);
      }
      if (status != 200) throw _status(status);
      if ((response.contentLength ?? 0) > _responseLimit) {
        throw const ArchiveUploadFailure(ArchiveUploadFailureKind.protocol);
      }
      final bytes = BytesBuilder(copy: false);
      await (() async {
        await for (final chunk in response.stream) {
          cancellation?._check();
          if (bytes.length + chunk.length > _responseLimit) {
            throw const ArchiveUploadFailure(ArchiveUploadFailureKind.protocol);
          }
          bytes.add(chunk);
        }
      })().timeout(timeout - timer.elapsed);
      cancellation?._check();
      final decoded = jsonDecode(utf8.decode(bytes.takeBytes()));
      if (decoded is! Map<String, dynamic>) {
        throw const ArchiveUploadFailure(ArchiveUploadFailureKind.protocol);
      }
      return _Reply(status, decoded);
    } on ArchiveUploadFailure {
      rethrow;
    } on FormatException {
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.protocol);
    } catch (_) {
      if (cancellation?.isCancelled == true) {
        throw const ArchiveUploadFailure(ArchiveUploadFailureKind.cancelled);
      }
      throw const ArchiveUploadFailure(ArchiveUploadFailureKind.network);
    } finally {
      unsubscribe?.call();
      client.close();
    }
  }
}
