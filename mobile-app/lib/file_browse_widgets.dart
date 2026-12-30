import 'package:flutter/material.dart';

import 'document_actions.dart';
import 'file_browse.dart';
import 'models.dart';

class FileTypeIcon extends StatelessWidget {
  final FileKind kind;
  const FileTypeIcon({super.key, required this.kind});

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final dark = scheme.brightness == Brightness.dark;
    // Small semantic accents within the existing graphite/cobalt design;
    // each has a distinct shape and text label (not color-only recognition).
    final (icon, color) = switch (kind) {
      FileKind.folder => (Icons.folder_outlined, scheme.primary),
      FileKind.document => (Icons.description_outlined, scheme.primary),
      FileKind.pdf => (Icons.picture_as_pdf_outlined, scheme.error),
      FileKind.spreadsheet => (
        Icons.table_chart_outlined,
        dark ? const Color(0xFF8DD3CE) : const Color(0xFF316D72),
      ),
      FileKind.presentation => (
        Icons.slideshow_outlined,
        dark ? const Color(0xFFF1BE73) : const Color(0xFF92631A),
      ),
      FileKind.image => (
        Icons.image_outlined,
        dark ? const Color(0xFFC5B5FF) : const Color(0xFF6550A3),
      ),
      FileKind.audio => (Icons.audio_file_outlined, scheme.primary),
      FileKind.video => (Icons.video_file_outlined, scheme.primary),
      FileKind.textCode => (Icons.code, scheme.onSurfaceVariant),
      FileKind.archive => (
        Icons.archive_outlined,
        dark ? const Color(0xFFF1BE73) : const Color(0xFF92631A),
      ),
      FileKind.other => (
        Icons.insert_drive_file_outlined,
        scheme.onSurfaceVariant,
      ),
    };
    return Icon(icon, color: color, semanticLabel: kind.label, size: 24);
  }
}

class FileSourceSelector extends StatelessWidget {
  final int source;
  final ValueChanged<int> onChanged;
  const FileSourceSelector({
    super.key,
    required this.source,
    required this.onChanged,
  });

  @override
  Widget build(BuildContext context) => LayoutBuilder(
    builder: (context, constraints) {
      // A segmented control is compact at normal scale. At large type/narrow
      // widths let the same two accessible options wrap, never clip labels.
      if (constraints.maxWidth < 330 ||
          MediaQuery.textScalerOf(context).scale(14) > 18) {
        return Wrap(
          spacing: 8,
          runSpacing: 6,
          children: [
            ChoiceChip(
              label: const Text('电脑文件'),
              avatar: const Icon(Icons.computer),
              selected: source == 0,
              onSelected: (_) => onChanged(0),
            ),
            ChoiceChip(
              label: const Text('服务器存档'),
              avatar: const Icon(Icons.cloud_outlined),
              selected: source == 1,
              onSelected: (_) => onChanged(1),
            ),
          ],
        );
      }
      return SegmentedButton<int>(
        segments: const [
          ButtonSegment(
            value: 0,
            label: Text('电脑文件'),
            icon: Icon(Icons.computer),
          ),
          ButtonSegment(
            value: 1,
            label: Text('服务器存档'),
            icon: Icon(Icons.cloud_outlined),
          ),
        ],
        showSelectedIcon: false,
        selected: {source},
        onSelectionChanged: (v) => onChanged(v.first),
      );
    },
  );
}

class FileBrowseControls extends StatelessWidget {
  final FileBrowseOptions options;
  final ValueChanged<FileBrowseOptions> onChanged;
  const FileBrowseControls({
    super.key,
    required this.options,
    required this.onChanged,
  });

  @override
  Widget build(BuildContext context) => Column(
    crossAxisAlignment: CrossAxisAlignment.start,
    children: [
      Wrap(
        spacing: 8,
        runSpacing: 4,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: [
          PopupMenuButton<FileSortField>(
            key: const ValueKey('file-sort'),
            tooltip: '排序方式',
            onSelected: (v) => onChanged(options.withSort(v)),
            itemBuilder:
                (_) => [
                  for (final sort in FileSortField.values)
                    CheckedPopupMenuItem(
                      value: sort,
                      checked: options.sort == sort,
                      child: Text(sort.label),
                    ),
                ],
            child: Semantics(
              button: true,
              label: '排序：${options.sort.label}',
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 8,
                  vertical: 12,
                ),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    const Icon(Icons.sort, size: 20),
                    const SizedBox(width: 6),
                    Flexible(child: Text(options.sort.label)),
                    const Icon(Icons.arrow_drop_down),
                  ],
                ),
              ),
            ),
          ),
          OutlinedButton.icon(
            key: const ValueKey('file-sort-direction'),
            onPressed: () => onChanged(options.toggleDirection()),
            icon: Icon(
              options.ascending ? Icons.arrow_upward : Icons.arrow_downward,
            ),
            label: Text(options.ascending ? '升序' : '降序'),
          ),
        ],
      ),
      Wrap(
        spacing: 6,
        runSpacing: 4,
        children: [
          for (final filter in FileTypeFilter.values)
            ChoiceChip(
              key: ValueKey('file-filter-${filter.name}'),
              label: Text(filter.label),
              selected: options.filter == filter,
              onSelected: (_) => onChanged(options.withFilter(filter)),
            ),
        ],
      ),
      if (options.filter != FileTypeFilter.all)
        Text(
          '文件夹仍可浏览，类型筛选仅影响文件。',
          style: Theme.of(context).textTheme.bodySmall,
        ),
    ],
  );
}

class FileBrowseStatus extends StatelessWidget {
  final bool loading;
  final bool noMatch;
  final bool hasFolders;
  final VoidCallback? onClear;
  const FileBrowseStatus({
    super.key,
    this.loading = false,
    this.noMatch = false,
    this.hasFolders = false,
    this.onClear,
  });

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    if (loading) {
      return Semantics(
        label: '正在加载文件列表',
        container: true,
        child: Card(
          child: Padding(
            padding: const EdgeInsets.all(14),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                const Text('正在获取文件…'),
                const SizedBox(height: 10),
                for (var i = 0; i < 3; i++) ...[
                  ExcludeSemantics(
                    child: Row(
                      children: [
                        Container(
                          width: 36,
                          height: 36,
                          decoration: BoxDecoration(
                            color: scheme.surfaceContainerHighest,
                            borderRadius: BorderRadius.circular(8),
                          ),
                        ),
                        const SizedBox(width: 10),
                        Expanded(
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              FractionallySizedBox(
                                widthFactor: 0.75,
                                child: Container(
                                  height: 12,
                                  color: scheme.surfaceContainerHighest,
                                ),
                              ),
                              const SizedBox(height: 7),
                              FractionallySizedBox(
                                widthFactor: 0.45,
                                child: Container(
                                  height: 9,
                                  color: scheme.surfaceContainerHighest,
                                ),
                              ),
                            ],
                          ),
                        ),
                      ],
                    ),
                  ),
                  if (i < 2) const SizedBox(height: 12),
                ],
              ],
            ),
          ),
        ),
      );
    }
    return Card(
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Icon(
              noMatch ? Icons.search_off : Icons.folder_open,
              color: scheme.primary,
            ),
            const SizedBox(width: 12),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    noMatch ? '没有匹配文件' : '当前没有文件',
                    style: const TextStyle(fontWeight: FontWeight.w600),
                  ),
                  const SizedBox(height: 4),
                  Text(
                    noMatch
                        ? (hasFolders ? '可进入文件夹或清除筛选。' : '换一个关键词或清除筛选。')
                        : '文件夹为空或尚无存档。',
                    style: Theme.of(context).textTheme.bodySmall,
                  ),
                  if (noMatch && onClear != null) ...[
                    const SizedBox(height: 8),
                    OutlinedButton.icon(
                      key: const ValueKey('clear-file-filters'),
                      onPressed: onClear,
                      icon: const Icon(Icons.clear_all),
                      label: const Text('清除搜索与筛选'),
                    ),
                  ],
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class FileBrowseRow extends StatelessWidget {
  final FileEntry entry;
  final bool searching, enabled, busy;
  final VoidCallback onOpen;
  final ValueChanged<DocumentAction> onAction;
  final VoidCallback? onDelete;
  const FileBrowseRow({
    super.key,
    required this.entry,
    required this.searching,
    required this.enabled,
    required this.busy,
    required this.onOpen,
    required this.onAction,
    this.onDelete,
  });

  @override
  Widget build(BuildContext context) {
    final kind = classifyFile(entry);
    final subtitle =
        entry.isDir
            ? (searching ? entry.relativePath : kind.label)
            : '${kind.label} · ${entry.formattedSize}${searching ? ' · ${entry.relativePath}' : ''}';
    return ListTile(
      leading: FileTypeIcon(kind: kind),
      title: Text(entry.fileName, maxLines: 2, overflow: TextOverflow.ellipsis),
      subtitle: Text(subtitle, maxLines: 3, overflow: TextOverflow.ellipsis),
      trailing:
          busy
              ? const Icon(Icons.hourglass_top, semanticLabel: '下载中')
              : entry.isDir
              ? const Icon(Icons.chevron_right)
              : DocumentOperationMenu(
                enabled: enabled && !busy,
                onAction: onAction,
                onDelete: onDelete,
              ),
      onTap: enabled && !busy ? onOpen : null,
    );
  }
}
