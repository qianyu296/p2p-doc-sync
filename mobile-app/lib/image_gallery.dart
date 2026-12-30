import 'dart:io';

import 'package:flutter/material.dart';

import 'bounded_image_preview.dart';
import 'document_actions.dart';
import 'download_service.dart';
import 'download_job.dart';
import 'transfer_cancel_control.dart';
import 'file_browse.dart';
import 'file_tree.dart';
import 'models.dart';
import 'preview_page.dart';

bool isGalleryImage(FileEntry file) =>
    !file.isDir &&
    const {
      'png',
      'jpg',
      'jpeg',
      'gif',
      'webp',
      'bmp',
    }.contains(fileExtension(file.fileName));

List<FileEntry> galleryEntries(
  List<FileEntry> source,
  FileEntry selected,
  FileBrowseOptions options,
) {
  final parent = FileTree.parentOf(selected.relativePath);
  return List.unmodifiable(
    options
        .withFilter(FileTypeFilter.all)
        .apply(
          FileTree(source)
              .children(parent)
              .where(
                (item) =>
                    FileTree.parentOf(item.relativePath) == parent &&
                    isGalleryImage(item),
              ),
        ),
  );
}

/// One gallery keeps its initial exact source and credential generation.
/// Invalidated requests may finish at the transport boundary, but results
/// are discarded and must never enter the gallery or a subsequent route.
class GalleryScope {
  final bool Function() current;
  final ValueNotifier<int> changes;
  bool _closed = false;
  final void Function()? onJobChanged;
  DownloadJob? job;
  GalleryScope(this.current, this.changes, {this.onJobChanged});
  void jobChanged() {
    if (active) onJobChanged?.call();
  }

  void attachJob(DownloadJob value) {
    job = value;
    jobChanged();
  }

  bool get active => !_closed && current();
  void close() => _closed = true;
  void requireActive() {
    if (!active) throw const GalleryScopeExpired();
  }
}

class GalleryScopeExpired implements Exception {
  const GalleryScopeExpired();
}

class GalleryDocument {
  final VerifiedDocument document;
  final DownloadReceipt receipt;
  const GalleryDocument(this.document, this.receipt);
  Future<void> discard() async {
    try {
      await File(document.path).parent.delete(recursive: true);
    } on FileSystemException {
      /* Private cache cleanup is best effort. */
    }
  }
}

typedef GalleryLoader =
    Future<GalleryDocument> Function(FileEntry entry, GalleryScope scope);

class ImageGalleryPage extends StatefulWidget {
  final List<FileEntry> entries;
  final int initialIndex;
  final GalleryScope scope;
  final GalleryLoader load;
  const ImageGalleryPage({
    super.key,
    required this.entries,
    required this.initialIndex,
    required this.scope,
    required this.load,
  });
  @override
  State<ImageGalleryPage> createState() => _ImageGalleryPageState();
}

class _ImageGalleryPageState extends State<ImageGalleryPage> {
  late int _index;
  int _request = 0;
  GalleryDocument? _loaded;
  bool _failed = false;
  TransferCancelled? _cancelled;
  GalleryScope? _activeRequest;
  bool _zoomed = false;
  @override
  void initState() {
    super.initState();
    _index = widget.initialIndex;
    widget.scope.changes.addListener(_scopeChanged);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _select(_index);
    });
  }

  void _scopeChanged() {
    if (!widget.scope.active && mounted) {
      _request++;
      setState(() {
        _loaded = null;
        _cancelled = null;
        _failed = false;
      });
    }
  }

  Future<void> _select(int index) async {
    if (!widget.scope.active || index < 0 || index >= widget.entries.length)
      return;
    final request = ++_request;
    setState(() {
      _index = index;
      _loaded = null;
      _failed = false;
      _cancelled = null;
      _zoomed = false;
    });
    try {
      final requestScope = GalleryScope(
        () => mounted && request == _request && widget.scope.active,
        widget.scope.changes,
        onJobChanged: () {
          if (mounted && request == _request) setState(() {});
        },
      );
      _activeRequest = requestScope;
      final result = await widget.load(widget.entries[index], requestScope);
      if (!mounted || request != _request || !widget.scope.active) {
        await result.discard();
        return;
      }
      setState(() => _loaded = result);
    } catch (error) {
      if (mounted && request == _request && widget.scope.active) {
        setState(() {
          if (error is TransferCancelled) {
            _cancelled = error;
          } else {
            _failed = true;
          }
        });
      }
    }
  }

  @override
  void dispose() {
    widget.scope.changes.removeListener(_scopeChanged);
    widget.scope.close();
    _request++;
    super.dispose();
  }

  Widget _controls() => SafeArea(
    top: false,
    child: Row(
      mainAxisAlignment: MainAxisAlignment.spaceBetween,
      children: [
        IconButton(
          tooltip: '上一张',
          onPressed:
              widget.scope.active && _index > 0
                  ? () => _select(_index - 1)
                  : null,
          icon: const Icon(Icons.chevron_left),
        ),
        Expanded(
          child: Text(
            '${_index + 1} / ${widget.entries.length}',
            textAlign: TextAlign.center,
          ),
        ),
        IconButton(
          tooltip: '下一张',
          onPressed:
              widget.scope.active && _index + 1 < widget.entries.length
                  ? () => _select(_index + 1)
                  : null,
          icon: const Icon(Icons.chevron_right),
        ),
      ],
    ),
  );
  @override
  Widget build(BuildContext context) {
    final entry = widget.entries[_index];
    final item = _loaded;
    if (widget.scope.active && item != null) {
      return PreviewPage(
        title: entry.fileName,
        document: item.document,
        routeLabel: item.receipt.displayLabel,
        listedModifiedAt: entry.modifiedAt,
        canAct: () => widget.scope.active && identical(_loaded, item),
        imageBody: BoundedImagePreview(
          key: ValueKey(item.document.path),
          file: File(item.document.path),
          expectedSize: item.document.sizeBytes,
          onZoomChanged: (zoomed) => setState(() => _zoomed = zoomed),
          onSwipe: (direction) {
            if (!_zoomed) _select(_index + direction);
          },
        ),
        imageNavigation: _controls(),
      );
    }
    return Scaffold(
      appBar: AppBar(
        title: Text(
          entry.fileName,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
        ),
      ),
      body: Center(
        child: SingleChildScrollView(
          padding: const EdgeInsets.all(24),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (!widget.scope.active)
                const Text('文件来源授权已变化，请返回列表重新打开。')
              else if (_cancelled != null)
                Text(_cancelled.toString())
              else if (_failed) ...[
                const Text('图片下载未完成或校验失败。'),
                TextButton(
                  onPressed: () => _select(_index),
                  child: const Text('重试'),
                ),
              ] else ...[
                const CircularProgressIndicator(),
                const SizedBox(height: 12),
                const Text('正在下载并校验图片…'),
                if (_activeRequest?.job != null)
                  TransferCancelControl(job: _activeRequest!.job!),
              ],
            ],
          ),
        ),
      ),
      bottomNavigationBar: _controls(),
    );
  }
}
