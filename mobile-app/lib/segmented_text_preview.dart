import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:open_filex/open_filex.dart';

import 'preview_text.dart';

/// A local-only pager; no archive/P2P credentials or network request is
/// retained. It displays one independently decoded page at a time.
class SegmentedTextPreview extends StatefulWidget {
  final File file;
  final int expectedSize;
  final int pageBytes;
  final bool markdownAsText;
  final bool Function()? canAct;
  const SegmentedTextPreview({
    super.key,
    required this.file,
    required this.expectedSize,
    this.pageBytes = maxPreviewSegmentBytes,
    this.markdownAsText = false,
    this.canAct,
  });
  @override
  State<SegmentedTextPreview> createState() => _SegmentedTextPreviewState();
}

class _SegmentedTextPreviewState extends State<SegmentedTextPreview> {
  static const _historyLimit = 128;
  final _offsets = <int>[0];
  PreviewTextSegment? _page;
  DateTime? _modified;
  int _epoch = 0;
  bool _loading = true;
  Object? _error;

  @override
  void initState() {
    super.initState();
    unawaited(_load(0, initial: true));
  }

  @override
  void didUpdateWidget(covariant SegmentedTextPreview oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.file.path != widget.file.path ||
        oldWidget.expectedSize != widget.expectedSize ||
        oldWidget.pageBytes != widget.pageBytes) {
      _offsets
        ..clear()
        ..add(0);
      _modified = null;
      _page = null;
      _loading = true;
      _error = null;
      unawaited(_load(0, initial: true));
    }
  }

  Future<void> _load(
    int offset, {
    bool initial = false,
    bool next = false,
    bool previous = false,
  }) async {
    final generation = ++_epoch;
    if (!initial)
      setState(() {
        _loading = true;
        _error = null;
      });
    try {
      final file = widget.file;
      final size = widget.expectedSize;
      final maxBytes = widget.pageBytes;
      final identity = _modified ?? (await file.stat()).modified;
      final result = await readPreviewTextSegment(
        file,
        offset: offset,
        expectedSize: size,
        expectedModified: identity,
        maxBytes: maxBytes,
      );
      if (!mounted || generation != _epoch) return;
      setState(() {
        _modified = identity;
        if (next) {
          _offsets.add(offset);
          if (_offsets.length > _historyLimit) _offsets.removeAt(0);
        } else if (previous && _offsets.length > 1) {
          _offsets.removeLast();
        } else if (offset == 0 && !initial) {
          _offsets
            ..clear()
            ..add(0);
        }
        _page = result;
        _loading = false;
        _error = null;
      });
    } catch (error) {
      if (!mounted || generation != _epoch) return;
      setState(() {
        _error = error;
        _loading = false;
      });
    }
  }

  @override
  void dispose() {
    _epoch++;
    super.dispose();
  }

  Future<void> _openExternal() async {
    if (widget.canAct?.call() == false) return;
    try {
      final result = await OpenFilex.open(widget.file.path);
      if (mounted && result.type != ResultType.done)
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(const SnackBar(content: Text('无法打开本地应用。')));
    } catch (_) {
      if (mounted)
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(const SnackBar(content: Text('无法打开本地应用。')));
    }
  }

  @override
  Widget build(BuildContext context) {
    final page = _page;
    final error = _error;
    if (_loading && page == null)
      return const Center(child: CircularProgressIndicator());
    final message =
        error is PreviewTextChanged
            ? '本机预览文件已变化，请重新下载后预览。'
            : error is FormatException
            ? '该分段不是有效的 UTF-8 文本，未替换损坏字符。可用支持原始编码的本地应用打开。'
            : '无法读取文件，请重新下载或用本地应用打开。';
    final content = Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (widget.markdownAsText)
          Padding(
            padding: const EdgeInsets.fromLTRB(12, 8, 12, 0),
            child: Text(
              '大型 Markdown 以纯文本分段显示。',
              style: Theme.of(context).textTheme.bodySmall,
            ),
          ),
        if (page != null) ...[
          Padding(
            padding: const EdgeInsets.fromLTRB(12, 8, 12, 3),
            child: Text(
              page.totalBytes == 0
                  ? '空文本'
                  : '字节 ${page.startByte + 1}–${page.endByte} / ${page.totalBytes}',
              style: Theme.of(context).textTheme.bodySmall,
              key: const ValueKey('segment-range'),
            ),
          ),
          if (_loading) const LinearProgressIndicator(),
        ],
        if (error != null)
          Padding(
            padding: const EdgeInsets.all(12),
            child: Text(
              message,
              key: const ValueKey('segment-error'),
              style: TextStyle(color: Theme.of(context).colorScheme.error),
            ),
          ),
        Padding(
          padding: const EdgeInsets.all(14),
          child:
              page == null || page.text.isEmpty
                  ? Center(child: Text(error != null ? '无法预览' : '文件为空'))
                  : SelectableText(
                    page.text,
                    style: const TextStyle(
                      fontFamily: 'monospace',
                      fontSize: 13,
                    ),
                  ),
        ),
      ],
    );
    final controls = Padding(
      padding: const EdgeInsets.fromLTRB(12, 4, 12, 8),
      child: Wrap(
        spacing: 8,
        runSpacing: 4,
        alignment: WrapAlignment.center,
        children: [
          if (page != null && page.startByte > 0)
            OutlinedButton(
              key: const ValueKey('segment-first'),
              onPressed: _loading ? null : () => _load(0),
              child: const Text('第一段'),
            ),
          if (_offsets.length > 1)
            OutlinedButton(
              key: const ValueKey('segment-prev'),
              onPressed:
                  _loading
                      ? null
                      : () =>
                          _load(_offsets[_offsets.length - 2], previous: true),
              child: const Text('上一段'),
            ),
          if (page?.hasNext == true)
            FilledButton(
              key: const ValueKey('segment-next'),
              onPressed:
                  _loading ? null : () => _load(page!.endByte, next: true),
              child: const Text('下一段'),
            ),
          if (error != null)
            OutlinedButton(
              key: const ValueKey('segment-external'),
              onPressed: _openExternal,
              child: const Text('用本地应用打开'),
            ),
        ],
      ),
    );
    return LayoutBuilder(
      builder: (context, constraints) {
        // In a very short split-screen, keep navigation scrollable rather than
        // assigning a negative viewport height to a giant text segment.
        if (constraints.maxHeight < 200) {
          return SingleChildScrollView(
            key: ValueKey(page?.startByte),
            child: Column(children: [controls, content]),
          );
        }
        return Column(
          children: [
            Expanded(
              child: SingleChildScrollView(
                key: ValueKey(page?.startByte),
                child: content,
              ),
            ),
            controls,
          ],
        );
      },
    );
  }
}
