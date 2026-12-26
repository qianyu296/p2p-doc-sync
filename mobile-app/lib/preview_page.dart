import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_markdown/flutter_markdown.dart';
import 'package:open_filex/open_filex.dart';

class PreviewPage extends StatelessWidget {
  final String title;
  final String localPath;
  final String routeLabel;

  const PreviewPage({
    super.key,
    required this.title,
    required this.localPath,
    required this.routeLabel,
  });

  String get _ext {
    final idx = localPath.lastIndexOf('.');
    return idx >= 0 ? localPath.substring(idx + 1).toLowerCase() : '';
  }

  bool get _isImage =>
      const {'png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp'}.contains(_ext);

  bool get _isMarkdown => const {'md', 'markdown'}.contains(_ext);

  bool get _isText =>
      const {'txt', 'log', 'json', 'csv', 'xml', 'yaml', 'yml', 'toml', 'rs', 'dart'}
          .contains(_ext);

  @override
  Widget build(BuildContext context) {
    final file = File(localPath);
    return Scaffold(
      appBar: AppBar(
        title: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(title, style: const TextStyle(fontSize: 16)),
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

    if (_isMarkdown) {
      return FutureBuilder<String>(
        future: file.readAsString(),
        builder: (context, snapshot) {
          if (!snapshot.hasData) {
            return const Center(child: CircularProgressIndicator());
          }
          return Markdown(data: snapshot.data!);
        },
      );
    }

    if (_isText) {
      return FutureBuilder<String>(
        future: file.readAsString(),
        builder: (context, snapshot) {
          if (snapshot.hasError) {
            return Center(child: Text('读取失败: ${snapshot.error}'));
          }
          if (!snapshot.hasData) {
            return const Center(child: CircularProgressIndicator());
          }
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

    // Office docs (.docx/.xlsx/.pptx), PDFs, and other binaries open via local apps.
    return Center(
      child: Padding(
        padding: const EdgeInsets.all(24),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(Icons.description_outlined, size: 64, color: Colors.blue),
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
