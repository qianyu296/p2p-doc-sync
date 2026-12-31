import 'dart:async';

import 'package:flutter/material.dart';

import 'archive_upload_queue.dart';
import 'archive_upload_service.dart';
import 'inbound_documents.dart';

/// Dedicated explicit-confirmation workflow. A share notification only opens
/// the queue; neither importing nor opening this screen starts a transfer.
class ArchiveUploadPage extends StatefulWidget {
  final AndroidInboundDocuments documents;
  final UploadQueueJournal journal;
  final ArchiveUploadService? service;
  final String? target;
  final String initialFolder;
  final bool Function() isCurrent;
  final VoidCallback onPublished;
  const ArchiveUploadPage({
    super.key,
    required this.documents,
    required this.journal,
    required this.service,
    required this.target,
    required this.initialFolder,
    required this.isCurrent,
    required this.onPublished,
  });
  @override
  State<ArchiveUploadPage> createState() => _ArchiveUploadPageState();
}

class _ArchiveUploadPageState extends State<ArchiveUploadPage>
    with WidgetsBindingObserver {
  InboundQueue? _queue;
  String? _notice;
  bool _busy = false;
  bool _importing = false;
  bool _cancelRequested = false;
  ArchiveUploadCancellation? _cancel;
  ArchiveUploadProgress? _progress;
  String? _activeName;
  int _generation = 0;
  bool get _allowed =>
      widget.service != null && widget.target != null && widget.isCurrent();

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    widget.documents.setOnChanged(() => unawaited(_refresh()));
    unawaited(_refresh());
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) unawaited(_refresh());
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    widget.documents.setOnChanged(null);
    _cancel?.cancel();
    super.dispose();
  }

  Future<void> _refresh() async {
    final generation = ++_generation;
    try {
      final queue = await widget.documents.listBatches();
      if (!mounted || generation != _generation) return;
      setState(() {
        _queue = queue;
      });
    } on InboundDocumentException catch (error) {
      if (mounted && generation == _generation)
        setState(() => _notice = error.message);
    }
  }

  Future<void> _pick() async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _importing = true;
      _notice = null;
    });
    try {
      await widget.documents.pickFiles();
    } on InboundDocumentException catch (error) {
      if (mounted) setState(() => _notice = error.message);
    } finally {
      await _refresh();
      if (mounted)
        setState(() {
          _busy = false;
          _importing = false;
          _cancelRequested = false;
        });
    }
  }

  Future<void> _stop() async {
    if (_cancelRequested) return;
    setState(() => _cancelRequested = true);
    if (_importing) {
      try {
        await widget.documents.cancelImport();
      } on InboundDocumentException catch (error) {
        if (mounted) setState(() => _notice = error.message);
      }
    } else {
      _cancel?.cancel();
    }
  }

  Future<void> _confirmAndUpload(InboundBatchSummary batch) async {
    if (_busy || !_allowed) return;
    // Hold the UI lock before reading durable state or showing confirmation.
    setState(() {
      _busy = true;
      _notice = null;
    });
    final cancellation = ArchiveUploadCancellation();
    try {
      final existing = await widget.journal.load(batch);
      if (!mounted || !_allowed) return;
      // A claimed stage with a missing record could reflect interrupted
      // persistence or data loss. Never silently retarget it as a new upload.
      if (batch.state == InboundBatchState.claimed && existing == null) {
        setState(() => _notice = '原任务记录缺失，不能重新绑定目标。请保留并核对远端，或明确清理后重新导入。');
        return;
      }
      final paths =
          existing?.map((e) => e.path).toList() ??
          batch.files
              .map(
                (f) =>
                    widget.initialFolder.isEmpty
                        ? f.displayName
                        : '${widget.initialFolder}/${f.displayName}',
              )
              .toList();
      final confirmedPaths = await showDialog<List<String>>(
        context: context,
        builder:
            (_) => _UploadConfirmation(
              target: widget.target!,
              batch: batch,
              paths: paths,
              existing: existing,
            ),
      );
      if (confirmedPaths == null || !mounted || !_allowed) return;
      setState(() {
        _cancel = cancellation;
        _activeName = '验证文件与授权';
      });
      final source = await widget.documents.claimBatch(batch.batchId);
      if (source.files.length != batch.files.length)
        throw const FormatException('Invalid batch');
      for (var i = 0; i < source.files.length; i++) {
        final before = batch.files[i];
        final after = source.files[i].summary;
        if (before.displayName != after.displayName ||
            before.sha256 != after.sha256 ||
            before.sizeBytes != after.sizeBytes)
          throw const FormatException('Changed batch');
      }
      final service = widget.service!;
      final jobs = <ArchiveUploadJob>[];
      for (var i = 0; i < source.files.length; i++) {
        if (!_allowed || cancellation.isCancelled) {
          if (mounted)
            setState(
              () =>
                  _notice =
                      cancellation.isCancelled
                          ? "上传尚未开始，已停止验证。"
                          : "存档目标已变化，已停止。",
            );
          return;
        }
        final job = await service.prepareUpload(
          stagedFile: source.files[i].stagedFile,
          uploadRoot: source.uploadRoot,
          relativePath: confirmedPaths[i],
          expectedResumeFingerprint: existing?[i].fingerprint,
          cancellation: cancellation,
        );
        if (job.sizeBytes != batch.files[i].sizeBytes ||
            job.sha256 != batch.files[i].sha256) {
          throw const FormatException('Changed batch');
        }
        jobs.add(job);
      }
      // All target/content bindings are durable before the first guarded write.
      final entries =
          existing ??
          jobs
              .map(
                (job) => UploadQueueEntry(
                  job.relativePath,
                  job.resumeFingerprint,
                  false,
                ),
              )
              .toList();
      await widget.journal.save(batch.batchId, entries);
      for (var i = 0; i < jobs.length; i++) {
        if (!_allowed || cancellation.isCancelled) break;
        if (entries[i].done) continue;
        if (mounted)
          setState(() {
            _activeName = '${i + 1}/${jobs.length} · ${entries[i].path}';
            _progress = null;
          });
        final receipt = await service.upload(
          jobs[i],
          cancellation: cancellation,
          onProgress: (p) {
            if (mounted) setState(() => _progress = p);
          },
        );
        if (receipt.sizeBytes != jobs[i].sizeBytes ||
            receipt.sha256 != jobs[i].sha256) {
          throw const FormatException('Invalid receipt');
        }
        entries[i] = UploadQueueEntry(
          entries[i].path,
          entries[i].fingerprint,
          true,
        );
        await widget.journal.save(batch.batchId, entries);
        widget.onPublished();
      }
      if (mounted)
        setState(
          () =>
              _notice =
                  entries.every((e) => e.done)
                      ? '全部文件已确认上传。可手动清理本机暂存。'
                      : '上传已停止，保留原任务以便明确重试。',
        );
    } on ArchiveUploadFailure catch (error) {
      if (mounted) setState(() => _notice = error.message);
    } on InboundDocumentException catch (error) {
      if (mounted) setState(() => _notice = error.message);
    } catch (_) {
      if (mounted) setState(() => _notice = '暂存或任务记录未确认，已停止。请保留暂存并重试核对。');
    } finally {
      await _refresh();
      if (mounted)
        setState(() {
          _busy = false;
          _cancel = null;
          _cancelRequested = false;
          _activeName = null;
          _progress = null;
        });
    }
  }

  Future<void> _discard(InboundBatchSummary batch) async {
    if (_busy) return;
    setState(() => _busy = true);
    try {
      final confirm = await showDialog<bool>(
        context: context,
        builder:
            (c) => AlertDialog(
              title: const Text('删除本机暂存？'),
              content: const Text(
                '仅删除应用暂存及本地恢复记录，不删除原文件或远端文件。未确认的远端提交仍可能存在；清理后不能恢复本任务。',
              ),
              actions: [
                TextButton(
                  onPressed: () => Navigator.pop(c, false),
                  child: const Text('返回'),
                ),
                FilledButton(
                  onPressed: () => Navigator.pop(c, true),
                  child: const Text('删除本机暂存'),
                ),
              ],
            ),
      );
      if (confirm != true) return;
      if (batch.state == InboundBatchState.pending) {
        await widget.documents.discardPending(batch.batchId);
      } else {
        await widget.documents.deleteClaimed(batch.batchId);
      }
      await widget.journal.remove(batch.batchId);
    } on InboundDocumentException catch (error) {
      if (mounted) setState(() => _notice = error.message);
    } catch (_) {
      if (mounted) setState(() => _notice = '本机任务记录清理未确认');
    } finally {
      await _refresh();
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) => PopScope(
    canPop: !_busy,
    child: Scaffold(
      appBar: AppBar(title: const Text('存档上传与分享接收')),
      body: ListView(
        padding: const EdgeInsets.all(16),
        children: [
          Text(
            _allowed ? '当前存档：${widget.target}' : '当前存档未验证读取及上传授权，请先在「我的」完成授权。',
          ),
          const Text('电脑 P2P 上传尚未开放。不会自动上传或切换目标。'),
          FilledButton.icon(
            onPressed: _busy ? null : _pick,
            icon: const Icon(Icons.upload_file),
            label: const Text('选择文件'),
          ),
          if (_busy && (_importing || _cancel != null)) ...[
            Text(_activeName ?? '正在读取系统文件'),
            LinearProgressIndicator(
              value:
                  _progress == null || _progress!.totalBytes == 0
                      ? null
                      : _progress!.acknowledgedBytes / _progress!.totalBytes,
            ),
            if (_progress != null)
              Text(
                '服务器确认 ${_progress!.acknowledgedBytes} / ${_progress!.totalBytes} 字节 · ${_progress!.phase == ArchiveUploadPhase.complete ? "已确认" : "待提交确认"}',
              ),
            OutlinedButton(
              onPressed: _cancelRequested ? null : _stop,
              child: Text(_cancelRequested ? '正在停止，请等待' : '取消当前操作'),
            ),
          ],
          if (_notice != null) Text(_notice!),
          if (_queue?.notice != null)
            Text(InboundDocumentException(_queue!.notice!).message),
          if (_queue == null)
            const Text('正在读取暂存列表')
          else if (_queue!.batches.isEmpty)
            const Text('暂无待上传文件'),
          for (final batch in _queue?.batches ?? <InboundBatchSummary>[])
            Card(
              child: Padding(
                padding: const EdgeInsets.all(12),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      '${batch.source == InboundSource.share ? "系统分享" : "选择文件"} · ${batch.files.length} 项 · ${batch.totalBytes} 字节',
                    ),
                    for (final file in batch.files) Text(file.displayName),
                    Wrap(
                      children: [
                        FilledButton(
                          onPressed:
                              _busy || !_allowed
                                  ? null
                                  : () => _confirmAndUpload(batch),
                          child: Text(
                            batch.state == InboundBatchState.claimed
                                ? '核对 / 重试原任务'
                                : '选择目标并确认',
                          ),
                        ),
                        TextButton(
                          onPressed: _busy ? null : () => _discard(batch),
                          child: const Text('清理本机暂存'),
                        ),
                      ],
                    ),
                  ],
                ),
              ),
            ),
        ],
      ),
    ),
  );
}

class _UploadConfirmation extends StatefulWidget {
  final String target;
  final InboundBatchSummary batch;
  final List<String> paths;
  final List<UploadQueueEntry>? existing;
  const _UploadConfirmation({
    required this.target,
    required this.batch,
    required this.paths,
    required this.existing,
  });
  @override
  State<_UploadConfirmation> createState() => _UploadConfirmationState();
}

class _UploadConfirmationState extends State<_UploadConfirmation> {
  late final List<TextEditingController> _paths =
      widget.paths.map((p) => TextEditingController(text: p)).toList();
  bool get _valid =>
      _paths.every((p) => validArchiveUploadPath(p.text)) &&
      _paths.map((p) => p.text.toLowerCase()).toSet().length == _paths.length;
  @override
  void dispose() {
    for (final p in _paths) {
      p.dispose();
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: const Text('确认上传到当前 HTTPS 存档'),
    content: SingleChildScrollView(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(widget.target),
          Text(
            '${widget.batch.files.length} 项 · 总计 ${widget.batch.totalBytes} 字节',
          ),
          const Text('目标路径相对于存档根目录，不覆盖不同内容。'),
          if (widget.existing != null) const Text('恢复原任务，路径不能更改。原目标或凭据变化会停止。'),
          for (var i = 0; i < _paths.length; i++) ...[
            Text(
              '${widget.batch.files[i].displayName} · ${widget.batch.files[i].sizeBytes} 字节',
            ),
            TextField(
              controller: _paths[i],
              readOnly: widget.existing != null,
              onChanged: (_) => setState(() {}),
              decoration: InputDecoration(
                labelText: widget.existing?[i].done == true ? '已确认上传' : '存档路径',
              ),
            ),
          ],
          if (!_valid) const Text('路径无效或重复，请修正。'),
        ],
      ),
    ),
    actions: [
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: const Text('取消'),
      ),
      FilledButton(
        onPressed:
            !_valid
                ? null
                : () =>
                    Navigator.pop(context, _paths.map((p) => p.text).toList()),
        child: Text(widget.existing == null ? '确认上传' : '确认核对 / 重试'),
      ),
    ],
  );
}
