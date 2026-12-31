import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'archive_upload_service.dart'
    show archiveUploadMaxBytes, validArchiveUploadPath;

const _maxBatchFiles = 16;
const _maxBatches = 16;
const _maxTotalFiles = 64;
final _batchId = RegExp(r'^[0-9a-f]{32}$');
final _hash = RegExp(r'^[0-9a-f]{64}$');
const _notices = {
  'busy',
  'permission',
  'quota',
  'cancelled',
  'integrity',
  'cleanup',
  'storage',
  'missing',
  'inactive',
  'invalid',
  'source',
};

enum InboundSource { picker, share }

enum InboundBatchState { pending, claimed }

enum InboundCancelResult { requested, alreadyStaged, none }

/// No native error text or provider URI is surfaced to the user/diagnostic.
class InboundDocumentException implements Exception {
  final String code;
  const InboundDocumentException(this.code);

  String get message => switch (code) {
    'busy' => '正在处理其他文件，请稍后重试',
    'permission' => '没有临时读取权限，请重新选择或分享文件',
    'quota' => '待上传暂存数量或容量已达上限',
    'cancelled' => '文件导入已取消',
    'integrity' => '暂存文件完整性校验未通过',
    'cleanup' => '私有暂存清理未确认',
    'storage' => '本机私有暂存不可用',
    'missing' => '该暂存批次不存在',
    'inactive' => '请返回应用前台重试',
    'invalid' => '文件导入请求或响应无效',
    _ => '无法读取系统分享或选择的文件',
  };

  @override
  String toString() => message;
}

Never _invalid() => throw const InboundDocumentException('invalid');

Map<Object?, Object?> _map(Object? value) =>
    value is Map ? Map<Object?, Object?>.from(value) : _invalid();

String _id(Object? value) =>
    value is String && value.length == 32 && _batchId.hasMatch(value)
        ? value
        : _invalid();

class InboundFileSummary {
  final String displayName;
  final int sizeBytes;
  final String sha256;
  const InboundFileSummary._(this.displayName, this.sizeBytes, this.sha256);

  factory InboundFileSummary._parse(Map<Object?, Object?> value) {
    final name = value['displayName'];
    final size = value['sizeBytes'];
    final digest = value['sha256'];
    if (name is! String ||
        name.isEmpty ||
        name.startsWith('.') ||
        name.contains('/') ||
        utf8.encode(name).length > 240 ||
        !validArchiveUploadPath(name) ||
        size is! int ||
        size < 0 ||
        size > archiveUploadMaxBytes ||
        digest is! String ||
        digest.length != 64 ||
        !_hash.hasMatch(digest)) {
      _invalid();
    }
    return InboundFileSummary._(name, size, digest);
  }
}

/// Before explicit confirmation, a batch contains only safe names, actual
/// byte counts and digests. No provider URI or local path is exposed.
class InboundBatchSummary {
  final String batchId;
  final InboundSource source;
  final InboundBatchState state;
  final List<InboundFileSummary> files;
  final int totalBytes;
  const InboundBatchSummary._(
    this.batchId,
    this.source,
    this.state,
    this.files,
    this.totalBytes,
  );

  factory InboundBatchSummary._parse(
    Map<Object?, Object?> json, {
    bool claimedWithPaths = false,
  }) {
    if (json.keys.toSet().difference({
      'batchId',
      'source',
      'state',
      'totalBytes',
      'files',
      if (claimedWithPaths) 'uploadRoot',
    }).isNotEmpty)
      _invalid();
    final id = _id(json['batchId']);
    final source = switch (json['source']) {
      'picker' => InboundSource.picker,
      'share' => InboundSource.share,
      _ => _invalid(),
    };
    final state = switch (json['state']) {
      'pending' => InboundBatchState.pending,
      'claimed' => InboundBatchState.claimed,
      _ => _invalid(),
    };
    if (claimedWithPaths && state != InboundBatchState.claimed) _invalid();
    final raw = json['files'];
    final total = json['totalBytes'];
    if (raw is! List ||
        raw.isEmpty ||
        raw.length > _maxBatchFiles ||
        total is! int ||
        total < 0 ||
        total > archiveUploadMaxBytes)
      _invalid();
    final files = <InboundFileSummary>[];
    final names = <String>{};
    for (final item in raw) {
      final fields = _map(item);
      if (!claimedWithPaths && fields.containsKey('stagedPath')) _invalid();
      if (fields.keys.toSet().difference({
        'displayName',
        'sizeBytes',
        'sha256',
        if (claimedWithPaths) 'stagedPath',
      }).isNotEmpty)
        _invalid();
      final file = InboundFileSummary._parse(fields);
      if (!names.add(file.displayName.toLowerCase())) _invalid();
      files.add(file);
    }
    if (files.fold<int>(0, (sum, f) => sum + f.sizeBytes) != total ||
        (!claimedWithPaths && json.containsKey('uploadRoot')))
      _invalid();
    return InboundBatchSummary._(
      id,
      source,
      state,
      List.unmodifiable(files),
      total,
    );
  }
}

class InboundQueue {
  final List<InboundBatchSummary> batches;
  final String? notice;
  const InboundQueue._(this.batches, this.notice);
}

class InboundStagedFile {
  final InboundFileSummary summary;
  final File stagedFile;
  const InboundStagedFile._(this.summary, this.stagedFile);
}

/// Only returned by explicit local claim. For each user-confirmed destination
/// pass stagedFile/uploadRoot to ArchiveUploadService.prepareUpload. The
/// transport rehashes the file, rechecks target owner and never auto-uploads.
/// Don't delete a claimed batch while any transfer uses its source files.
class InboundClaimedBatch {
  final InboundBatchSummary summary;
  final Directory uploadRoot;
  final List<InboundStagedFile> files;
  const InboundClaimedBatch._(this.summary, this.uploadRoot, this.files);
}

class AndroidInboundDocuments {
  static const channel = MethodChannel(
    'com.local.p2p_doc_sync_mobile/inbound_documents',
  );

  /// One listener per screen/app controller; refresh with listBatches at
  /// startup, resume and on this notification. The event has no URI or data.
  void setOnChanged(void Function()? listener) {
    channel.setMethodCallHandler(
      listener == null
          ? null
          : (call) async {
            if (call.method == 'inboundChanged' && call.arguments == null)
              listener();
          },
    );
  }

  Future<Object?> _invoke(String method, [Map<String, Object>? args]) async {
    try {
      return await channel.invokeMethod<Object?>(method, args);
    } on PlatformException catch (error) {
      throw InboundDocumentException(
        _notices.contains(error.code) ? error.code : 'source',
      );
    } on MissingPluginException {
      throw const InboundDocumentException('source');
    } catch (_) {
      throw const InboundDocumentException('source');
    }
  }

  /// Launch the trusted system file picker. A successful result is only
  /// app-private staging, still awaiting explicit destination confirmation.
  Future<InboundBatchSummary?> pickFiles() async {
    final result = _map(await _invoke('pickFiles'));
    if (result['status'] == 'cancelled') return null;
    if (result['status'] != 'staged') _invalid();
    final batch = InboundBatchSummary._parse(_map(result['batch']));
    if (batch.source != InboundSource.picker ||
        batch.state != InboundBatchState.pending)
      _invalid();
    return batch;
  }

  Future<InboundQueue> listBatches() async {
    final result = _map(await _invoke('listBatches'));
    final batches = result['batches'];
    final notice = result['notice'];
    if (batches is! List ||
        batches.length > _maxBatches ||
        (notice != null && (notice is! String || !_notices.contains(notice))))
      _invalid();
    final ids = <String>{};
    final parsed = <InboundBatchSummary>[];
    var total = 0;
    var count = 0;
    for (final batch in batches) {
      final item = InboundBatchSummary._parse(_map(batch));
      if (!ids.add(item.batchId)) _invalid();
      total += item.totalBytes;
      count += item.files.length;
      parsed.add(item);
    }
    if (total > archiveUploadMaxBytes || count > _maxTotalFiles) _invalid();
    return InboundQueue._(List.unmodifiable(parsed), notice as String?);
  }

  /// Call only after explicit local confirmation of the batch/target. A
  /// previously claimed batch may be explicitly reopened for recovery; still
  /// no network action in this method and no untrusted URI/path passed back.
  Future<InboundClaimedBatch> claimBatch(String batchId) async {
    _id(batchId);
    final result = _map(await _invoke('claimBatch', {'batchId': batchId}));
    final summary = InboundBatchSummary._parse(result, claimedWithPaths: true);
    if (summary.batchId != batchId) _invalid();
    final root = result['uploadRoot'];
    if (root is! String ||
        !Directory(root).isAbsolute ||
        !root.endsWith('/archive-upload') ||
        root.contains('//') ||
        root.contains('\\') ||
        root.contains('\u0000') ||
        root.split('/').any((part) => part == '.' || part == '..'))
      _invalid();
    final files = result['files'] as List;
    final staged = <InboundStagedFile>[];
    for (var i = 0; i < files.length; i++) {
      final path = _map(files[i])['stagedPath'];
      // Native-generated opaque path, not the sender's display name.
      final expected =
          '$root/claimed-$batchId/blob-${i.toString().padLeft(2, '0')}.bin';
      if (path is! String || path != expected || !File(path).isAbsolute)
        _invalid();
      staged.add(InboundStagedFile._(summary.files[i], File(path)));
    }
    return InboundClaimedBatch._(
      summary,
      Directory(root),
      List.unmodifiable(staged),
    );
  }

  /// Delete only the pending batch, not its source provider document.
  Future<void> discardPending(String batchId) =>
      _delete('discardPending', batchId);

  /// After upload is complete/stopped (never while it reads a stage), an
  /// explicit deletion of the app-owned claimed batch. No remote delete.
  Future<void> deleteClaimed(String batchId) =>
      _delete('deleteClaimed', batchId);

  Future<void> _delete(String method, String id) async {
    _id(id);
    if (await _invoke(method, {'batchId': id}) != 'deleted') _invalid();
  }

  /// A cancellation request is not proof that provider IO has stopped. Poll
  /// queue/change result; if the batch already staged, explicitly discard it.
  Future<InboundCancelResult> cancelImport() async => switch (await _invoke(
    'cancelImport',
  )) {
    'requested' => InboundCancelResult.requested,
    'already_staged' => InboundCancelResult.alreadyStaged,
    'none' => InboundCancelResult.none,
    _ => _invalid(),
  };
}
