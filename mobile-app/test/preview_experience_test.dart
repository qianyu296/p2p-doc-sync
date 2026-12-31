import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/document_actions.dart';
import 'package:p2p_doc_sync_mobile/download_service.dart';
import 'package:p2p_doc_sync_mobile/main.dart';
import 'package:p2p_doc_sync_mobile/preview_page.dart';
import 'package:p2p_doc_sync_mobile/segmented_text_preview.dart';

void main() {
  for (final brightness in [Brightness.light, Brightness.dark]) {
    testWidgets(
      'actual verified preview detail and save/share fit narrow 2x $brightness',
      (tester) async {
        tester.view.physicalSize = const Size(320, 700);
        tester.view.devicePixelRatio = 1;
        tester.platformDispatcher.textScaleFactorTestValue = 2;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
        final doc = VerifiedDocument.fromDownload(
          '/private/p2p-preview-1/合同.pdf',
          const DownloadReceipt(
            route: 'ServerArchive',
            sizeBytes: 2048,
            elapsedMs: 7,
            sha256Hex:
                'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
            failedRoutes: [],
          ),
        );
        await tester.pumpWidget(
          MaterialApp(
            theme: docSyncTheme(brightness),
            home: PreviewPage(
              title: '非常长的合同 文件名称.pdf',
              document: doc,
              routeLabel: '服务器 10GB 存档',
              listedModifiedAt: DateTime(2026, 12, 30, 10, 20, 30),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(find.byKey(const ValueKey('preview-save')), findsOneWidget);
        expect(find.byKey(const ValueKey('preview-share')), findsOneWidget);
        await tester.tap(find.byKey(const ValueKey('preview-details')));
        await tester.pumpAndSettle();
        expect(find.text('文件详情'), findsWidgets);
        expect(find.text('2.0 KiB（2048 B）'), findsOneWidget);
        expect(find.text('2026-12-30 10:20:30（本地时间）'), findsOneWidget);
        expect(find.textContaining('下载时已通过 SHA-256 校验'), findsOneWidget);
        expect(find.text('服务器 10GB 存档'), findsOneWidget);
        await Scrollable.ensureVisible(
          tester.element(find.text('关闭')),
          alignment: 0.5,
        );
        await tester.pumpAndSettle();
        await tester.tap(find.text('关闭'));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
      },
    );
  }

  testWidgets(
    'actual segmented preview moves forward/back and never substitutes malformed bytes',
    (tester) async {
      final folder = await tester.runAsync(
        () => Directory.systemTemp.createTemp('segment-widget-'),
      );
      final file = File('${folder!.path}/test.log');
      addTearDown(() => folder.delete(recursive: true));
      await tester.runAsync(
        () => file.writeAsBytes([65, 66, 67, 68, 69, 70, 71, 72, 0xff]),
      );
      Future<void> waitForIo() async {
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 100)),
        );
        await tester.pumpAndSettle();
      }

      await tester.runAsync(() async {
        await tester.pumpWidget(
          MaterialApp(
            home: Scaffold(
              body: SegmentedTextPreview(
                file: file,
                expectedSize: 9,
                pageBytes: 4,
              ),
            ),
          ),
        );
        await Future<void>.delayed(const Duration(milliseconds: 100));
      });
      await tester.pumpAndSettle();
      expect(find.text('ABCD'), findsOneWidget);
      expect(find.text('字节 1–4 / 9'), findsOneWidget);
      await tester.runAsync(() async {
        await tester.tap(find.byKey(const ValueKey('segment-next')));
        await Future<void>.delayed(const Duration(milliseconds: 100));
      });
      await waitForIo();
      expect(find.text('EFGH'), findsOneWidget);
      expect(find.text('ABCD'), findsNothing);
      await tester.runAsync(() async {
        await tester.tap(find.byKey(const ValueKey('segment-next')));
        await Future<void>.delayed(const Duration(milliseconds: 100));
      });
      await waitForIo();
      expect(find.textContaining('不是有效的 UTF-8'), findsOneWidget);
      expect(find.text('EFGH'), findsOneWidget);
      expect(find.text('\uFFFD'), findsNothing);
      await tester.runAsync(() async {
        await tester.tap(find.byKey(const ValueKey('segment-prev')));
        await Future<void>.delayed(const Duration(milliseconds: 100));
      });
      await waitForIo();
      expect(find.text('ABCD'), findsOneWidget);
      expect(find.byKey(const ValueKey('segment-error')), findsNothing);
      expect(tester.takeException(), isNull);
    },
  );
}
