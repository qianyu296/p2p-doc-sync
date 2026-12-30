import 'file_tree.dart';
import 'models.dart';

enum FileKind {
  folder('文件夹'),
  document('文档'),
  pdf('PDF'),
  spreadsheet('表格'),
  presentation('演示文稿'),
  image('图片'),
  audio('音频'),
  video('视频'),
  textCode('文本 / 代码'),
  archive('压缩包'),
  other('文件');

  final String label;
  const FileKind(this.label);

  bool get isDocument => const {
    FileKind.document,
    FileKind.pdf,
    FileKind.spreadsheet,
    FileKind.presentation,
    FileKind.textCode,
  }.contains(this);
}

String fileExtension(String basename) {
  final dot = basename.lastIndexOf('.');
  return dot > 0 && dot < basename.length - 1
      ? basename.substring(dot + 1).toLowerCase()
      : '';
}

FileKind classifyFile(FileEntry entry) {
  if (entry.isDir) return FileKind.folder;
  final ext = fileExtension(entry.fileName);
  if (ext == 'pdf') return FileKind.pdf;
  if (const {'doc', 'docx', 'rtf', 'odt', 'wps', 'pages'}.contains(ext))
    return FileKind.document;
  if (const {
    'xls',
    'xlsx',
    'xlsm',
    'ods',
    'csv',
    'tsv',
    'et',
    'numbers',
  }.contains(ext))
    return FileKind.spreadsheet;
  if (const {'ppt', 'pptx', 'odp', 'dps', 'key'}.contains(ext))
    return FileKind.presentation;
  if (const {
    'png',
    'jpg',
    'jpeg',
    'gif',
    'webp',
    'bmp',
    'heic',
    'heif',
    'svg',
    'ico',
    'tiff',
    'avif',
  }.contains(ext))
    return FileKind.image;
  if (const {
    'mp3',
    'wav',
    'flac',
    'aac',
    'm4a',
    'ogg',
    'opus',
    'wma',
  }.contains(ext))
    return FileKind.audio;
  if (const {
    'mp4',
    'mkv',
    'mov',
    'avi',
    'webm',
    'm4v',
    'wmv',
    'mpeg',
    'mpg',
  }.contains(ext))
    return FileKind.video;
  if (const {
    'md',
    'markdown',
    'txt',
    'log',
    'json',
    'xml',
    'yaml',
    'yml',
    'toml',
    'ini',
    'conf',
    'rs',
    'dart',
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
  }.contains(ext))
    return FileKind.textCode;
  if (const {
    'zip',
    'rar',
    '7z',
    'tar',
    'gz',
    'bz2',
    'xz',
    'tgz',
    'tbz',
    'zst',
  }.contains(ext))
    return FileKind.archive;
  return FileKind.other;
}

enum FileSortField {
  modified('修改时间'),
  name('文件名'),
  size('文件大小');

  final String label;
  const FileSortField(this.label);
}

enum FileTypeFilter {
  all('全部'),
  documents('文档'),
  pictures('图片'),
  archives('压缩包');

  final String label;
  const FileTypeFilter(this.label);
  bool includes(FileEntry file) {
    final kind = classifyFile(file);
    // Do not strand a directory because its contents do not match a filter;
    // filtering is a view preference, not a capability boundary.
    if (kind == FileKind.folder || this == all) return true;
    return switch (this) {
      all => true,
      documents => kind.isDocument,
      pictures => kind == FileKind.image,
      archives => kind == FileKind.archive,
    };
  }
}

class FileBrowseOptions {
  final FileSortField sort;
  final bool ascending;
  final FileTypeFilter filter;
  const FileBrowseOptions({
    this.sort = FileSortField.modified,
    this.ascending = false,
    this.filter = FileTypeFilter.all,
  });

  FileBrowseOptions withSort(FileSortField value) => FileBrowseOptions(
    sort: value,
    ascending: value == sort ? ascending : value == FileSortField.name,
    filter: filter,
  );
  FileBrowseOptions withFilter(FileTypeFilter value) =>
      FileBrowseOptions(sort: sort, ascending: ascending, filter: value);
  FileBrowseOptions toggleDirection() =>
      FileBrowseOptions(sort: sort, ascending: !ascending, filter: filter);

  List<FileEntry> apply(Iterable<FileEntry> entries) {
    final files = entries.where(filter.includes).toList();
    files.sort((a, b) {
      // Folders always lead. The protocol is a flat file list, so virtual
      // folder size/mtime is not a reliable comparable file attribute.
      if (a.isDir != b.isDir) return a.isDir ? -1 : 1;
      final int order;
      if (a.isDir || sort == FileSortField.name) {
        order = a.fileName.toLowerCase().compareTo(b.fileName.toLowerCase());
      } else if (sort == FileSortField.size) {
        order = a.sizeBytes.compareTo(b.sizeBytes);
      } else {
        order = a.modifiedAt.compareTo(b.modifiedAt);
      }
      if (order != 0) {
        return a.isDir && sort != FileSortField.name || ascending
            ? order
            : -order;
      }
      // Deterministic tie-breaker, including Unicode and case variants with
      // duplicate basenames in different search-result directories.
      return a.relativePath.compareTo(b.relativePath);
    });
    return files;
  }
}

class FileBrowseView {
  final String folder, query;
  final FileBrowseOptions options;
  final List<FileEntry> rows;
  const FileBrowseView._(this.folder, this.query, this.options, this.rows);

  factory FileBrowseView.fromTree(
    FileTree tree,
    String currentFolder,
    String search,
    FileBrowseOptions options,
  ) {
    final folder = tree.nearestDirectory(currentFolder);
    final query = search.trim();
    final candidates =
        query.isEmpty ? tree.children(folder) : tree.search(query);
    return FileBrowseView._(folder, query, options, options.apply(candidates));
  }

  bool get narrowed => query.isNotEmpty || options.filter != FileTypeFilter.all;
  bool get noMatch =>
      narrowed &&
      (rows.isEmpty ||
          options.filter != FileTypeFilter.all &&
              rows.every((entry) => entry.isDir));
}
