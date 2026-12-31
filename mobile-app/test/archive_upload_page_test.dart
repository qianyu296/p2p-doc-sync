import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/archive_upload_page.dart';
import 'package:p2p_doc_sync_mobile/archive_upload_queue.dart';
import 'package:p2p_doc_sync_mobile/archive_upload_service.dart';
import 'package:p2p_doc_sync_mobile/inbound_documents.dart';
import 'package:p2p_doc_sync_mobile/models.dart';

final id = 'a' * 32;
final digest = 'b' * 64;
final fingerprint = 'v1:${'c' * 64}:${'d' * 64}';
final batch = {
  'batchId': id,
  'source': 'share',
  'state': 'pending',
  'totalBytes': 11,
  'files': [
    {'displayName': 'a.pdf', 'sizeBytes': 4, 'sha256': digest},
    {'displayName': 'b.pdf', 'sizeBytes': 7, 'sha256': digest},
  ],
};

class _LoadedJournal extends UploadQueueJournal {
  _LoadedJournal(super.directory);
  @override
  Future<List<UploadQueueEntry>?> load(InboundBatchSummary batch) async => [
    UploadQueueEntry("original/a.pdf", fingerprint, true),
    UploadQueueEntry("original/b.pdf", fingerprint, false),
  ];
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final docs = AndroidInboundDocuments();
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  final calls = <String>[];
  var claimed = false;
  late Directory tmp;
  late UploadQueueJournal journal;
  setUp(() async {
    tmp = await Directory.systemTemp.createTemp('archive-queue');
    journal = UploadQueueJournal(tmp);
    calls.clear();
    claimed = false;
    messenger.setMockMethodCallHandler(AndroidInboundDocuments.channel, (
      call,
    ) async {
      calls.add(call.method);
      if (call.method == 'listBatches')
        return {
          'batches': [
            {...batch, if (claimed) 'state': 'claimed'},
          ],
        };
      if (call.method == 'discardPending') return 'deleted';
      throw PlatformException(code: 'permission');
    });
  });
  tearDown(() async {
    docs.setOnChanged(null);
    messenger.setMockMethodCallHandler(AndroidInboundDocuments.channel, null);
    await tmp.delete(recursive: true);
  });

  test('only independent read + upload permits upload', () {
    ArchiveSession session(bool admin, bool read, bool upload) =>
        ArchiveSession(
          admin: admin,
          deviceId: 'device',
          canRead: read,
          canUpload: upload,
          canDelete: false,
        );
    expect(archiveUploadAllowed(null), false);
    expect(archiveUploadAllowed(session(true, true, true)), false);
    expect(archiveUploadAllowed(session(false, true, false)), false);
    expect(archiveUploadAllowed(session(false, false, true)), false);
    expect(archiveUploadAllowed(session(false, true, true)), true);
  });

  test(
    'durable journal retains original scope, completed per-file status and no raw token',
    () async {
      final summary = (await docs.listBatches()).batches.single;
      expect(await journal.load(summary), isNull);
      await journal.save(id, [
        UploadQueueEntry('a.pdf', fingerprint, true),
        UploadQueueEntry('b.pdf', fingerprint, false),
      ]);
      final restored = await UploadQueueJournal(tmp).load(summary);
      expect(restored!.map((e) => e.done), [true, false]);
      expect(restored.map((e) => e.path), ['a.pdf', 'b.pdf']);
      expect(restored.first.fingerprint, fingerprint);
      final raw = await File('${tmp.path}/$id.json').readAsString();
      expect(raw, isNot(contains('https://')));
      await File('${tmp.path}/$id.json').writeAsString('{}');
      await expectLater(journal.load(summary), throwsFormatException);
    },
  );

  ArchiveUploadPage page({
    bool allowed = true,
    UploadQueueJournal? existingJournal,
  }) => ArchiveUploadPage(
    documents: docs,
    journal: existingJournal ?? journal,
    service:
        allowed
            ? ArchiveUploadService(
              baseUrl: 'https://archive.example',
              authToken:
                  'a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3',
            )
            : null,
    target: allowed ? 'https://archive.example' : null,
    initialFolder: 'folder',
    isCurrent: () => allowed,
    onPublished: () {},
  );

  testWidgets(
    'shared batch does not claim or upload automatically; no authorization disables confirm',
    (tester) async {
      await tester.pumpWidget(MaterialApp(home: page(allowed: false)));
      await tester.pumpAndSettle();
      expect(find.textContaining('总计'), findsNothing);
      expect(find.text('a.pdf'), findsOneWidget);
      expect(calls, ['listBatches']);
      expect(
        tester
            .widget<FilledButton>(find.widgetWithText(FilledButton, '选择目标并确认'))
            .onPressed,
        isNull,
      );
    },
  );

  testWidgets(
    'explicit confirm shows target, count, names and validates path before claiming',
    (tester) async {
      await tester.pumpWidget(MaterialApp(home: page()));
      await tester.pumpAndSettle();
      await tester.tap(find.text('选择目标并确认'));
      // Journal read runs real filesystem IO in a runAsync zone.
      await tester.runAsync(() async {
        await Future<void>.delayed(const Duration(milliseconds: 100));
      });
      await tester.pumpAndSettle();
      expect(find.text('确认上传到当前 HTTPS 存档'), findsOneWidget);
      expect(find.text('2 项 · 总计 11 字节'), findsOneWidget);
      expect(find.text('https://archive.example'), findsOneWidget);
      expect(find.text('folder/a.pdf'), findsOneWidget);
      await tester.enterText(find.byType(TextField).first, '../bad');
      await tester.pump();
      expect(
        tester
            .widget<FilledButton>(find.widgetWithText(FilledButton, '确认上传'))
            .onPressed,
        isNull,
      );
      await tester.enterText(find.byType(TextField).first, 'folder/b.pdf');
      await tester.pump();
      expect(
        tester
            .widget<FilledButton>(find.widgetWithText(FilledButton, '确认上传'))
            .onPressed,
        isNull,
      );
      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();
      expect(calls, isNot(contains('claimBatch')));
    },
  );
  testWidgets(
    'confirmed recovery locks original path; claim only after explicit confirm',
    (tester) async {
      await tester.pumpWidget(
        MaterialApp(home: page(existingJournal: _LoadedJournal(tmp))),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.text('选择目标并确认'));
      await tester.runAsync(() async {
        await Future<void>.delayed(const Duration(milliseconds: 100));
      });
      await tester.pumpAndSettle();
      expect(find.text('original/a.pdf'), findsOneWidget);
      expect(find.text('original/b.pdf'), findsOneWidget);
      expect(
        tester.widget<TextField>(find.byType(TextField).first).readOnly,
        true,
      );
      expect(calls, isNot(contains('claimBatch')));
      await tester.tap(find.text('确认核对 / 重试'));
      await tester.pumpAndSettle();
      expect(calls.where((c) => c == 'claimBatch'), hasLength(1));
      expect(find.text('没有临时读取权限，请重新选择或分享文件'), findsOneWidget);
    },
  );
  testWidgets('claimed stage missing journal cannot be silently rebound', (
    tester,
  ) async {
    claimed = true;
    await tester.pumpWidget(MaterialApp(home: page()));
    await tester.pumpAndSettle();
    await tester.tap(find.text('核对 / 重试原任务'));
    await tester.runAsync(() async {
      await Future<void>.delayed(const Duration(milliseconds: 100));
    });
    await tester.pumpAndSettle();
    expect(find.textContaining('原任务记录缺失'), findsOneWidget);
    expect(calls, isNot(contains('claimBatch')));
    expect(find.text('确认上传到当前 HTTPS 存档'), findsNothing);
  });
}
