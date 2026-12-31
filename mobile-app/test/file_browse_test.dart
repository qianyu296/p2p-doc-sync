import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/document_actions.dart';
import 'package:p2p_doc_sync_mobile/file_browse.dart';
import 'package:p2p_doc_sync_mobile/file_browse_widgets.dart';
import 'package:p2p_doc_sync_mobile/file_tree.dart';
import 'package:p2p_doc_sync_mobile/main.dart';
import 'package:p2p_doc_sync_mobile/models.dart';

FileEntry f(String path, {int bytes = 1, int day = 1, bool dir = false}) =>
    FileEntry(
      relativePath: path,
      sizeBytes: bytes,
      modifiedAt: DateTime.utc(2026, 1, day),
      isDir: dir,
    );

void main() {
  test(
    'file kinds are extension based and document filter includes office, PDF, text',
    () {
      final examples = {
        'report.DOCX': FileKind.document,
        'a.PDF': FileKind.pdf,
        'table.xlsx': FileKind.spreadsheet,
        'deck.Pptx': FileKind.presentation,
        'photo.JPEG': FileKind.image,
        'song.flac': FileKind.audio,
        'movie.mp4': FileKind.video,
        'notes.md': FileKind.textCode,
        'code.rs': FileKind.textCode,
        'a.tar.gz': FileKind.archive,
        'hidden': FileKind.other,
      };
      for (final e in examples.entries) {
        expect(classifyFile(f(e.key)), e.value);
      }
      expect(classifyFile(f('folder.pdf', dir: true)), FileKind.folder);
      expect(FileTypeFilter.documents.includes(f('a.xlsx')), isTrue);
      expect(FileTypeFilter.documents.includes(f('a.md')), isTrue);
      expect(FileTypeFilter.documents.includes(f('a.png')), isFalse);
      expect(FileTypeFilter.pictures.includes(f('folder', dir: true)), isTrue);
    },
  );

  test(
    'stable sort and global search preserve source hierarchy and exact FileEntry',
    () {
      final z = f('folder/z.TXT', bytes: 3, day: 2);
      final a = f('folder/a.txt', bytes: 6, day: 1);
      final image = f('folder/图像.png', bytes: 20, day: 3);
      final zip = f('folder/压缩.zip', bytes: 12, day: 2);
      final other = f('another/a.txt', bytes: 6, day: 1);
      final tree = FileTree([zip, z, a, image, other]);
      final options = const FileBrowseOptions();
      final folder = FileBrowseView.fromTree(tree, 'folder', '', options);
      expect(folder.rows, [image, z, zip, a]);
      final sortedName = options.withSort(FileSortField.name);
      expect(
        FileBrowseView.fromTree(tree, 'folder', '', sortedName).rows.take(2),
        [a, z],
      );
      final sortedSize = options.withSort(FileSortField.size).toggleDirection();
      expect(FileBrowseView.fromTree(tree, 'folder', '', sortedSize).rows, [
        z,
        a,
        zip,
        image,
      ]);
      final search = FileBrowseView.fromTree(
        tree,
        'folder',
        'a.txt',
        sortedName,
      );
      expect(search.rows, [other, a]);
      expect(search.rows.last, same(a));
      // Different source options are independent immutable values.
      final archiveOptions = options.withFilter(FileTypeFilter.archives);
      expect(FileBrowseView.fromTree(tree, 'folder', '', archiveOptions).rows, [
        zip,
      ]);
      expect(
        FileBrowseView.fromTree(tree, 'folder', '', options).rows.length,
        4,
      );
      final subset = FileBrowseView.fromTree(
        tree,
        'folder',
        'not here',
        archiveOptions,
      );
      expect(subset.noMatch, isTrue);
      expect(subset.folder, 'folder');
      final dirs = FileBrowseView.fromTree(
        tree,
        '',
        '',
        options.withFilter(FileTypeFilter.pictures),
      );
      expect(dirs.rows.every((r) => r.isDir), isTrue);
      expect(dirs.noMatch, isTrue);
      final cleared = FileBrowseView.fromTree(
        tree,
        'folder',
        '',
        archiveOptions.withFilter(FileTypeFilter.all),
      );
      expect(cleared.rows.length, 4);
      expect(cleared.folder, 'folder');
    },
  );

  for (final brightness in [Brightness.light, Brightness.dark]) {
    for (final scale in [1.5, 2.0]) {
      testWidgets(
        'actual file controls, source selector, rows and placeholders fit $brightness at ${scale}x',
        (tester) async {
          tester.view.physicalSize = const Size(320, 700);
          tester.view.devicePixelRatio = 1;
          tester.platformDispatcher.textScaleFactorTestValue = scale;
          addTearDown(tester.view.resetPhysicalSize);
          addTearDown(tester.view.resetDevicePixelRatio);
          addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
          var options = const FileBrowseOptions();
          int source = 0;
          var clears = 0, opens = 0;
          DocumentAction? selected;
          await tester.pumpWidget(
            MaterialApp(
              theme: docSyncTheme(brightness),
              home: Scaffold(
                body: StatefulBuilder(
                  builder:
                      (context, setState) => ListView(
                        children: [
                          FileSourceSelector(
                            source: source,
                            onChanged: (s) => setState(() => source = s),
                          ),
                          FileBrowseControls(
                            options: options,
                            onChanged: (v) => setState(() => options = v),
                          ),
                          FileBrowseRow(
                            entry: f(
                              'folder/非常长中文文档 文件名 how long is this filename.pdf',
                              bytes: 4096,
                            ),
                            searching: true,
                            enabled: true,
                            busy: false,
                            onOpen: () {
                              opens++;
                            },
                            onAction: (a) {
                              selected = a;
                            },
                          ),
                          FileBrowseStatus(
                            noMatch: true,
                            onClear: () {
                              clears++;
                            },
                          ),
                          const FileBrowseStatus(loading: true),
                          const FileBrowseStatus(),
                        ],
                      ),
                ),
              ),
            ),
          );
          await tester.pumpAndSettle();
          await tester.tap(find.text('服务器存档'));
          await tester.pumpAndSettle();
          expect(source, 1);
          await tester.ensureVisible(find.byKey(const ValueKey('file-sort')));
          await tester.tap(find.byKey(const ValueKey('file-sort')));
          await tester.pumpAndSettle();
          await tester.tap(find.widgetWithText(CheckedPopupMenuItem<FileSortField>, '文件大小'));
          await tester.pumpAndSettle();
          expect(options.sort, FileSortField.size);
          await tester.ensureVisible(
            find.byKey(const ValueKey('file-sort-direction')),
          );
          await tester.tap(find.byKey(const ValueKey('file-sort-direction')));
          await tester.pumpAndSettle();
          expect(options.ascending, isTrue);
          await tester.ensureVisible(
            find.byKey(const ValueKey('file-filter-pictures')),
          );
          await tester.tap(find.byKey(const ValueKey('file-filter-pictures')));
          await tester.pumpAndSettle();
          expect(options.filter, FileTypeFilter.pictures);
          await tester.scrollUntilVisible(find.byType(FileBrowseRow), 130);
          await tester.tap(find.byType(FileBrowseRow));
          await tester.pumpAndSettle();
          expect(opens, 1);
          await tester.tap(find.byTooltip('文件操作'));
          await tester.pumpAndSettle();
          await tester.tap(find.text('分享'));
          await tester.pumpAndSettle();
          expect(selected, DocumentAction.share);
          await tester.scrollUntilVisible(
            find.byKey(const ValueKey('clear-file-filters')),
            130,
          );
          await tester.tap(find.byKey(const ValueKey('clear-file-filters')));
          await tester.pumpAndSettle();
          expect(clears, 1);
          await tester.scrollUntilVisible(find.text('正在获取文件…'), 140);
          expect(find.text('正在获取文件…'), findsOneWidget);
          await tester.scrollUntilVisible(find.text('当前没有文件'), 140);
          expect(find.text('当前没有文件'), findsOneWidget);
          expect(tester.takeException(), isNull);
        },
      );
    }
  }
}
