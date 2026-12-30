import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_markdown_plus/flutter_markdown_plus.dart';
import 'package:open_filex/open_filex.dart';

import 'preview_text.dart';
import 'document_actions.dart';

class PreviewPage extends StatelessWidget {
  final String title;
  final VerifiedDocument document;
  String get localPath => document.path;
  final String routeLabel;

  const PreviewPage({
    super.key,
    required this.title,
    required this.document,
    required this.routeLabel,
  });

  String get _ext {
    final idx = localPath.lastIndexOf('.');
    return idx >= 0 ? localPath.substring(idx + 1).toLowerCase() : '';
  }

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
  }.contains(_ext);

  @override
  Widget build(BuildContext context) {
    final file = File(localPath);
    return Scaffold(
      appBar: AppBar(
        title: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(title, style: const TextStyle(fontSize: 16), maxLines: 1, overflow: TextOverflow.ellipsis),
            Text('传输链路: $routeLabel', style: const TextStyle(fontSize: 11)),
          ],
        ),
        actions: [
          IconButton(
            tooltip: '用本地应用打开',
            icon: const Icon(Icons.open_in_new),
            onPressed: () => OpenFilex.open(localPath),
          ),
        ],
      ),
      body: _buildBody(context, file),
      bottomNavigationBar: SafeArea(child: Padding(
        padding: const EdgeInsets.fromLTRB(12, 6, 12, 10),
        child: Row(children: [
          Expanded(child: FilledButton.icon(
            key: const ValueKey('preview-save'),
            icon: const Icon(Icons.download_outlined),
            label: const Text('保存到手机'),
            onPressed: () => presentDocumentAction(context, document, DocumentAction.save),
          )),
          const SizedBox(width: 10),
          Expanded(child: OutlinedButton.icon(
            key: const ValueKey('preview-share'),
            icon: const Icon(Icons.share_outlined),
            label: const Text('分享'),
            onPressed: () => presentDocumentAction(context, document, DocumentAction.share),
          )),
        ]),
      )),
    );
  }

  Widget _buildBody(BuildContext context, File file) {
    if (_isImage) {
      return InteractiveViewer(
        minScale: 0.5,
        maxScale: 5.0,
        child: Center(child: Image.file(file)),
      );
    }

    if (_isMarkdown || _isText) {
      return _BoundedTextPreview(file: file, markdown: _isMarkdown);
    }

    // Office docs (.docx/.xlsx/.pptx), PDFs, and other binaries open via local apps.
    return Center(
      child: Padding(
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
  final bool markdown;
  const _BoundedTextPreview({required this.file, required this.markdown});
  @override
  State<_BoundedTextPreview> createState() => _BoundedTextPreviewState();
}

class _BoundedTextPreviewState extends State<_BoundedTextPreview> {
  late Future<String> _text;
  @override
  void initState() {
    super.initState();
    _text = readBoundedPreviewText(widget.file);
  }

  @override
  void didUpdateWidget(covariant _BoundedTextPreview oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.file.path != widget.file.path)
      _text = readBoundedPreviewText(widget.file);
  }

  @override
  Widget build(BuildContext context) => FutureBuilder<String>(
    future: _text,
    builder: (context, snapshot) {
      if (snapshot.hasError) {
        final error = snapshot.error;
        final message = error is PreviewTextTooLarge
            ? '文件超过 2 MB，建议使用本地应用预览。'
            : error is FormatException
            ? '文件不是有效的 UTF-8 文本，请使用支持该编码的应用打开。'
            : '无法读取文件，请重新下载或用本地应用打开。';
        return Center(
          child: Padding(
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
      if (widget.markdown) return Markdown(data: snapshot.data!);
      return SingleChildScrollView(
        padding: const EdgeInsets.all(16),
        child: SelectableText(
          snapshot.data!,
          style: const TextStyle(fontFamily: 'monospace', fontSize: 13),
        ),
      );
    },
  );
}
