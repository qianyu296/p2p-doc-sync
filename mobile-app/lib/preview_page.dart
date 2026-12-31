import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_markdown_plus/flutter_markdown_plus.dart';
import 'package:open_filex/open_filex.dart';

import 'preview_text.dart';
import 'document_actions.dart';
import 'segmented_text_preview.dart';
import 'file_browse.dart';
import 'bounded_image_preview.dart';

class PreviewPage extends StatelessWidget {
  final String title;
  final VerifiedDocument document;
  String get localPath => document.path;
  final String routeLabel;
  final DateTime? listedModifiedAt;
  final bool Function()? canAct;
  final Widget? imageBody, imageNavigation;
  bool get _allowed => canAct?.call() ?? true;

  const PreviewPage({
    super.key,
    required this.title,
    required this.document,
    required this.routeLabel,
    this.listedModifiedAt,
    this.canAct,
    this.imageBody,
    this.imageNavigation,
  });

  String get _ext => fileExtension(title);

  bool get _isImage =>
      const {'png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp'}.contains(_ext);

  bool get _isMarkdown => const {'md', 'markdown'}.contains(_ext);

  bool get _isText => const {
    'txt',
    'log',
    'json',
    'csv',
    'xml',
    'yaml',
    'yml',
    'toml',
    'rs',
    'dart',
    'ini',
    'conf',
    'js',
    'ts',
    'jsx',
    'tsx',
    'py',
    'java',
    'kt',
    'c',
    'cpp',
    'h',
    'hpp',
    'html',
    'css',
    'sh',
    'sql',
    'go',
    'rb',
    'swift',
    'tsv',
  }.contains(_ext);

  String _formatSize(int bytes) {
    if (bytes < 1024) return '$bytes B';
    if (bytes < 1024 * 1024)
      return '${(bytes / 1024).toStringAsFixed(1)} KiB（$bytes B）';
    if (bytes < 1024 * 1024 * 1024)
      return '${(bytes / (1024 * 1024)).toStringAsFixed(2)} MiB（$bytes B）';
    return '${(bytes / (1024 * 1024 * 1024)).toStringAsFixed(2)} GiB（$bytes B）';
  }

  String _formatModified(DateTime? modified) {
    if (modified == null) return '未提供';
    final t = modified.toLocal();
    String pad(int value) => value.toString().padLeft(2, '0');
    return '${t.year}-${pad(t.month)}-${pad(t.day)} ${pad(t.hour)}:${pad(t.minute)}:${pad(t.second)}（本地时间）';
  }

  void _showDetails(BuildContext context) {
    showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      builder:
          (sheetContext) => SafeArea(
            child: SingleChildScrollView(
              padding: const EdgeInsets.all(20),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text(
                    '文件详情',
                    style: Theme.of(sheetContext).textTheme.titleLarge,
                  ),
                  const SizedBox(height: 12),
                  SelectableText(
                    title,
                    style: Theme.of(sheetContext).textTheme.titleMedium,
                  ),
                  const Divider(),
                  const Text('文件大小'),
                  SelectableText(_formatSize(document.sizeBytes)),
                  const SizedBox(height: 10),
                  const Text('列表记录的修改时间'),
                  SelectableText(_formatModified(listedModifiedAt)),
                  const SizedBox(height: 10),
                  const Text('完整性校验'),
                  const Text('下载时已通过 SHA-256 校验；保存和分享前仍会重新核验。'),
                  const SizedBox(height: 10),
                  const Text('本次实际传输链路'),
                  SelectableText(routeLabel),
                  const SizedBox(height: 12),
                  FilledButton(
                    onPressed: () => Navigator.pop(sheetContext),
                    child: const Text('关闭'),
                  ),
                ],
              ),
            ),
          ),
    );
  }

  Widget _documentButtons(BuildContext context) {
    final save = FilledButton.icon(
      key: const ValueKey('preview-save'),
      icon: const Icon(Icons.download_outlined),
      label: const Text('保存到手机'),
      onPressed: () {
        if (_allowed)
          presentDocumentAction(context, document, DocumentAction.save);
      },
    );
    final share = OutlinedButton.icon(
      key: const ValueKey('preview-share'),
      icon: const Icon(Icons.share_outlined),
      label: const Text('分享'),
      onPressed: () {
        if (_allowed)
          presentDocumentAction(context, document, DocumentAction.share);
      },
    );
    return SafeArea(
      child: Padding(
        padding: const EdgeInsets.fromLTRB(12, 6, 12, 10),
        child: LayoutBuilder(
          builder: (context, constraints) {
            if (constraints.maxWidth < 300 ||
                MediaQuery.textScalerOf(context).scale(14) > 18) {
              return Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [save, const SizedBox(height: 4), share],
              );
            }
            return Row(
              children: [
                Expanded(child: save),
                const SizedBox(width: 10),
                Expanded(child: share),
              ],
            );
          },
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final file = File(localPath);
    return Scaffold(
      appBar: AppBar(
        toolbarHeight:
            MediaQuery.textScalerOf(context).scale(16) > 22 ? 82 : 56,
        title: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              title,
              style: const TextStyle(fontSize: 16),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
            Text(
              '传输链路: $routeLabel',
              style: const TextStyle(fontSize: 11),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
          ],
        ),
        actions: [
          IconButton(
            key: const ValueKey('preview-details'),
            tooltip: '文件详情',
            icon: const Icon(Icons.info_outline),
            onPressed: () {
              if (_allowed) _showDetails(context);
            },
          ),
          IconButton(
            tooltip: '用本地应用打开',
            icon: const Icon(Icons.open_in_new),
            onPressed: () {
              if (_allowed) OpenFilex.open(localPath);
            },
          ),
        ],
      ),
      body: _buildBody(context, file),
      bottomNavigationBar:
          imageNavigation == null
              ? _documentButtons(context)
              : Column(
                mainAxisSize: MainAxisSize.min,
                children: [imageNavigation!, _documentButtons(context)],
              ),
    );
  }

  Widget _buildBody(BuildContext context, File file) {
    if (_isImage) {
      return imageBody ??
          BoundedImagePreview(
            key: ValueKey(localPath),
            file: file,
            expectedSize: document.sizeBytes,
          );
    }

    if (_isMarkdown) {
      return _BoundedTextPreview(
        file: file,
        expectedSize: document.sizeBytes,
        canAct: canAct,
      );
    }
    if (_isText) {
      return SegmentedTextPreview(
        file: file,
        expectedSize: document.sizeBytes,
        canAct: canAct,
      );
    }

    // Office docs (.docx/.xlsx/.pptx), PDFs, and other binaries open via local apps.
    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(24),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(
              Icons.description_outlined,
              size: 64,
              color: Colors.blue,
            ),
            const SizedBox(height: 16),
            Text(
              title,
              style: Theme.of(context).textTheme.titleMedium,
              textAlign: TextAlign.center,
            ),
            const SizedBox(height: 8),
            Text(
              '该格式（.$_ext）建议调用手机本地应用打开预览（如 WPS / 阅读器）',
              textAlign: TextAlign.center,
              style: const TextStyle(color: Colors.grey),
            ),
            const SizedBox(height: 24),
            FilledButton.icon(
              icon: const Icon(Icons.open_in_new),
              label: const Text('调用本地应用打开'),
              onPressed: () async {
                if (!_allowed) return;
                final res = await OpenFilex.open(localPath);
                if (context.mounted && res.type != ResultType.done) {
                  ScaffoldMessenger.of(context).showSnackBar(
                    SnackBar(content: Text('打开失败: ${res.message}')),
                  );
                }
              },
            ),
          ],
        ),
      ),
    );
  }
}

class _BoundedTextPreview extends StatefulWidget {
  final File file;
  final int expectedSize;
  final bool Function()? canAct;
  const _BoundedTextPreview({
    required this.file,
    required this.expectedSize,
    this.canAct,
  });
  @override
  State<_BoundedTextPreview> createState() => _BoundedTextPreviewState();
}

class _BoundedTextPreviewState extends State<_BoundedTextPreview> {
  late Future<String> _text;
  Future<String> _read() async {
    if (await widget.file.length() != widget.expectedSize)
      throw const PreviewTextChanged();
    return readBoundedPreviewText(widget.file);
  }

  @override
  void initState() {
    super.initState();
    _text = _read();
  }

  @override
  void didUpdateWidget(covariant _BoundedTextPreview oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.file.path != widget.file.path ||
        oldWidget.expectedSize != widget.expectedSize)
      _text = _read();
  }

  @override
  Widget build(BuildContext context) => FutureBuilder<String>(
    future: _text,
    builder: (context, snapshot) {
      if (snapshot.hasError) {
        final error = snapshot.error;
        if (error is PreviewTextTooLarge)
          return SegmentedTextPreview(
            file: widget.file,
            expectedSize: widget.expectedSize,
            markdownAsText: true,
            canAct: widget.canAct,
          );
        final message =
            error is FormatException
                ? '文件不是有效的 UTF-8 文本，请使用支持该编码的应用打开。'
                : '无法读取文件，请重新下载或用本地应用打开。';
        return Center(
          child: SingleChildScrollView(
            padding: const EdgeInsets.all(24),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                Text(message, textAlign: TextAlign.center),
                const SizedBox(height: 16),
                FilledButton.icon(
                  icon: const Icon(Icons.open_in_new),
                  label: const Text('用本地应用打开'),
                  onPressed: () async {
                    if (widget.canAct?.call() == false) return;
                    await OpenFilex.open(widget.file.path);
                  },
                ),
              ],
            ),
          ),
        );
      }
      if (!snapshot.hasData)
        return const Center(child: CircularProgressIndicator());
      return Markdown(data: snapshot.data!);
    },
  );
}
