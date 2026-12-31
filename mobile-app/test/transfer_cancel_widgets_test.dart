import 'dart:async';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/download_job.dart';
import 'package:p2p_doc_sync_mobile/image_gallery.dart';
import 'package:p2p_doc_sync_mobile/models.dart';
import 'package:p2p_doc_sync_mobile/transfer_cancel_control.dart';

final file = FileEntry(
  relativePath: 'doc.png',
  sizeBytes: 1024,
  modifiedAt: DateTime.utc(2026),
);
void main() {
  testWidgets(
    'actual gallery cancel waits for real worker, then no failure/retry or share',
    (tester) async {
      final changes = ValueNotifier<int>(0);
      final scope = GalleryScope(() => true, changes);
      final worker = Completer<GalleryDocument>();
      await tester.pumpWidget(
        MaterialApp(
          home: ImageGalleryPage(
            entries: [file],
            initialIndex: 0,
            scope: scope,
            load: (_, request) {
              final job = DownloadJob(onChanged: request.jobChanged);
              request.attachJob(job);
              return worker.future;
            },
          ),
        ),
      );
      await tester.pump();
      await tester.tap(find.byKey(const ValueKey('cancel-transfer')));
      await tester.pump();
      expect(find.textContaining('正在取消'), findsOneWidget);
      expect(find.text('传输已取消'), findsNothing);
      worker.completeError(const TransferCancelled());
      await tester.pumpAndSettle();
      expect(find.text('传输已取消'), findsOneWidget);
      expect(find.text('重试'), findsNothing);
      expect(find.byKey(const ValueKey('preview-share')), findsNothing);
      await tester.pumpWidget(const SizedBox());
      changes.dispose();
    },
  );

  testWidgets('unsupported native attempt exposes no fake cancel button', (
    tester,
  ) async {
    final job = DownloadJob()..startAttempt(cancellable: false);
    await tester.pumpWidget(
      MaterialApp(home: Scaffold(body: TransferCancelControl(job: job))),
    );
    expect(find.byKey(const ValueKey('cancel-transfer')), findsNothing);
    expect(job.requestCancel(), isFalse);
  });
  testWidgets(
    'actual active Transfer card 320dp 2x shows accepted request until completion',
    (tester) async {
      tester.view.physicalSize = const Size(320, 700);
      tester.view.devicePixelRatio = 1;
      tester.platformDispatcher.textScaleFactorTestValue = 2;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      late StateSetter redraw;
      final job = DownloadJob(onChanged: () => redraw(() {}));
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: StatefulBuilder(
              builder: (context, setState) {
                redraw = setState;
                return ListView(
                  children: [
                    ActiveTransferCard(
                      title: '一个非常非常非常长的文件名.docx',
                      route: '自建中继 P2P',
                      progress: const DownloadProgress(
                        1024,
                        2048,
                        512,
                        DownloadPhase.receiving,
                      ),
                      job: job,
                    ),
                  ],
                );
              },
            ),
          ),
        ),
      );
      await tester.tap(find.byKey(const ValueKey('cancel-transfer')));
      await tester.pump();
      expect(find.textContaining('正在取消'), findsOneWidget);
      expect(find.text('传输已取消'), findsNothing);
      expect(find.textContaining('续传 512 B'), findsOneWidget);
      expect(tester.takeException(), isNull);
    },
  );
}
