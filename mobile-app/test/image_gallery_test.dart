import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/bounded_image_preview.dart';
import 'package:p2p_doc_sync_mobile/document_actions.dart';
import 'package:p2p_doc_sync_mobile/download_service.dart';
import 'package:p2p_doc_sync_mobile/file_browse.dart';
import 'package:p2p_doc_sync_mobile/image_gallery.dart';
import 'package:p2p_doc_sync_mobile/models.dart';

FileEntry file(String path, {bool dir = false}) => FileEntry(
  relativePath: path,
  sizeBytes: 1,
  modifiedAt: DateTime(2026),
  isDir: dir,
);
void main() {
  test(
    'stable image siblings use exact parent and exclude unrelated/unsupported entries',
    () {
      final a = file('folder/甲.png'),
          b = file('folder/A.JPG'),
          c = file('other/A.JPG');
      final source = [
        a,
        b,
        c,
        file('folder/icon.svg'),
        file('folder/sub/deep.png'),
        file('folder/fake.png', dir: true),
      ];
      final result = galleryEntries(
        source,
        a,
        const FileBrowseOptions(sort: FileSortField.name, ascending: true),
      );
      expect(result, [b, a]);
      expect(galleryEntries(source, c, const FileBrowseOptions()), [c]);
    },
  );

  testWidgets(
    'lazy gallery disables actions pending, rejects stale callback and invalidated scope',
    (tester) async {
      tester.view.physicalSize = const Size(320, 700);
      tester.view.devicePixelRatio = 1;
      tester.platformDispatcher.textScaleFactorTestValue = 2;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      final root = await tester.runAsync(
        () => Directory.systemTemp.createTemp('gallery-test-'),
      );
      addTearDown(() => root!.delete(recursive: true));
      final changes = ValueNotifier<int>(0);
      final scope = GalleryScope(() => changes.value == 0, changes);
      final requests = <String, Completer<GalleryDocument>>{};
      final scopes = <GalleryScope>[];
      Future<GalleryDocument> result(String name) async {
        final dir = await root!.createTemp('p2p-preview-');
        final local = File('${dir.path}/$name');
        await local.writeAsBytes([0, 1, 2]);
        final receipt = DownloadReceipt(
          route: 'ServerArchive',
          sizeBytes: 3,
          elapsedMs: 1,
          sha256Hex: 'a' * 64,
          failedRoutes: [],
        );
        return GalleryDocument(
          VerifiedDocument.fromDownload(local.path, receipt),
          receipt,
        );
      }

      final first = await tester.runAsync(() => result('a.png'));
      final second = await tester.runAsync(() => result('b.png'));
      await tester.pumpWidget(
        MaterialApp(
          home: ImageGalleryPage(
            entries: [file('a.png'), file('b.png')],
            initialIndex: 0,
            scope: scope,
            load: (entry, request) {
              scopes.add(request);
              return (requests[entry.fileName] = Completer<GalleryDocument>())
                  .future;
            },
          ),
        ),
      );
      await tester.pump();
      expect(requests.keys, ['a.png']);
      expect(find.byKey(const ValueKey('preview-share')), findsNothing);
      await tester.tap(find.byTooltip('下一张'));
      await tester.pump();
      expect(requests.keys, ['a.png', 'b.png']);
      expect(scopes.first.active, isFalse);
      await tester.runAsync(() async {
        requests['a.png']!.complete(first!);
        await Future<void>.delayed(const Duration(milliseconds: 100));
      });
      expect(
        await tester.runAsync(() => File(first!.document.path).exists()),
        isFalse,
      );
      expect(find.byKey(const ValueKey('preview-share')), findsNothing);
      await tester.runAsync(() async {
        requests['b.png']!.complete(second!);
        await Future<void>.delayed(const Duration(milliseconds: 100));
      });
      await tester.pump();
      expect(find.byKey(const ValueKey('preview-share')), findsOneWidget);
      changes.value = 1;
      await tester.pump();
      expect(find.byKey(const ValueKey('preview-share')), findsNothing);
      expect(find.text('文件来源授权已变化，请返回列表重新打开。'), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
      changes.dispose();
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'bounded image rejects oversized encoded files and decodes small valid PNG',
    (tester) async {
      await tester.runAsync(() async {
        final root = await Directory.systemTemp.createTemp('bounded-image-');
        try {
          final f = File('${root.path}/test.png');
          final bytes = base64Decode(
            'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC',
          );
          await f.writeAsBytes(bytes);
          await expectLater(
            decodeBoundedImage(f, maxEncodedImageBytes + 1),
            throwsFormatException,
          );
          await expectLater(
            decodeBoundedImage(f, bytes.length + 1),
            throwsFormatException,
          );
          final image = await decodeBoundedImage(f, bytes.length);
          expect(image.width, 1);
          expect(image.height, 1);
          image.dispose();
          // A valid wide BMP must be decoded at <=2048px without losing ratio.
          final bmp = ByteData(54 + 4096 * 2 * 3);
          bmp.setUint16(0, 0x4d42, Endian.little);
          bmp.setUint32(2, bmp.lengthInBytes, Endian.little);
          bmp.setUint32(10, 54, Endian.little);
          bmp.setUint32(14, 40, Endian.little);
          bmp.setInt32(18, 4096, Endian.little);
          bmp.setInt32(22, 2, Endian.little);
          bmp.setUint16(26, 1, Endian.little);
          bmp.setUint16(28, 24, Endian.little);
          await f.writeAsBytes(bmp.buffer.asUint8List());
          final wide = await decodeBoundedImage(f, bmp.lengthInBytes);
          expect(wide.width, 2048);
          expect(wide.height, 1);
          wide.dispose();
        } finally {
          await root.delete(recursive: true);
        }
      });
    },
  );
  testWidgets('one-finger page swipe only when image is unzoomed', (
    tester,
  ) async {
    final dir = await tester.runAsync(
      () => Directory.systemTemp.createTemp('gallery-gesture-'),
    );
    addTearDown(() => dir!.delete(recursive: true));
    final local = File('${dir!.path}/a.png');
    final bytes = base64Decode(
      'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC',
    );
    await tester.runAsync(() => local.writeAsBytes(bytes));
    final directions = <int>[];
    await tester.runAsync(() async {
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: BoundedImagePreview(
              file: local,
              expectedSize: bytes.length,
              onSwipe: directions.add,
            ),
          ),
        ),
      );
      await Future<void>.delayed(const Duration(milliseconds: 100));
    });
    await tester.pump();
    final view = find.byType(InteractiveViewer);
    expect(view, findsOneWidget);
    await tester.drag(view, const Offset(-150, 0));
    expect(directions, [1]);
    final controller =
        tester.widget<InteractiveViewer>(view).transformationController!;
    // Programmatic transform exercises the same listener as pinch zoom.
    controller.value = Matrix4.diagonal3Values(2, 2, 1);
    await tester.pump();
    await tester.drag(view, const Offset(-150, 0));
    expect(directions, [1]);
    expect(tester.takeException(), isNull);
  });
}
