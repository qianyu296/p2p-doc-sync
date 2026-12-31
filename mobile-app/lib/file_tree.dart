import 'models.dart';

/// A virtual tree derived from the flat, already authorized relative paths.
/// No server protocol changes and no filesystem paths are synthesized for
/// fetching; only the original FileEntry for a file leaves this class.
class FileTree {
  final Map<String, FileEntry> _nodes = {};
  final Map<String, Map<String, FileEntry>> _children = {};

  FileTree(Iterable<FileEntry> source) {
    final valid = <FileEntry>[];
    for (final item in source) {
      final parts = item.relativePath.split('/');
      if (parts.isEmpty ||
          parts.any(
            (p) =>
                p.isEmpty ||
                p == '.' ||
                p == '..' ||
                p.contains('\\') ||
                p.contains('\u0000'),
          ))
        continue;
      valid.add(item);
      if (!item.isDir) _nodes[item.relativePath] = item;
    }
    for (final item in valid) {
      final parts = item.relativePath.split('/');
      // A file cannot simultaneously be a directory. Keep exact original
      // file nodes and skip inconsistent descendants.
      if (List.generate(
        parts.length - 1,
        (i) => parts.take(i + 1).join('/'),
      ).any((path) => _nodes[path]?.isDir == false))
        continue;
      for (var i = 0; i < parts.length; i++) {
        final path = parts.take(i + 1).join('/');
        if (i == parts.length - 1 && !item.isDir) {
          _nodes[path] = item;
        } else if (_nodes[path]?.isDir != false) {
          _nodes.putIfAbsent(
            path,
            () =>
                i == parts.length - 1 && item.isDir
                    ? item
                    : FileEntry(
                      relativePath: path,
                      sizeBytes: 0,
                      modifiedAt: item.modifiedAt,
                      isDir: true,
                    ),
          );
        }
        final entry = _nodes[path];
        if (entry != null) {
          final parent = parts.take(i).join('/');
          _children.putIfAbsent(parent, () => {})[path] = entry;
        }
      }
    }
  }

  static String parentOf(String path) {
    final slash = path.lastIndexOf('/');
    return slash < 0 ? '' : path.substring(0, slash);
  }

  /// Refreshes may remove a directory; navigate back to the nearest existing
  /// ancestor rather than freezing an empty stale path.
  String nearestDirectory(String path) {
    var current = path;
    while (current.isNotEmpty && _nodes[current]?.isDir != true) {
      current = parentOf(current);
    }
    return current;
  }

  static List<FileEntry> _sorted(Iterable<FileEntry> values) =>
      values.toList()..sort((a, b) {
        if (a.isDir != b.isDir) return a.isDir ? -1 : 1;
        final name = a.fileName.toLowerCase().compareTo(
          b.fileName.toLowerCase(),
        );
        return name != 0 ? name : a.relativePath.compareTo(b.relativePath);
      });

  List<FileEntry> children(String folder) => _sorted(
    _children[nearestDirectory(folder)]?.values ?? const <FileEntry>[],
  );

  /// Search remains global, matching filename/path as before, while clickable
  /// directory results allow the user to enter the matching folder.
  List<FileEntry> search(String query) {
    final lookup = query.trim().toLowerCase();
    if (lookup.isEmpty) return children('');
    final linked = _children.values.expand((c) => c.values).toSet();
    return _sorted(
      linked.where((item) => item.relativePath.toLowerCase().contains(lookup)),
    );
  }
}
