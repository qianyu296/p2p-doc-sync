// Opt-in only; launched by archive_upload_ui_real_lab.py with synthetic scope.
import 'dart:io';
import 'dart:convert';

import 'package:crypto/crypto.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/api_client.dart';
import 'package:p2p_doc_sync_mobile/archive_upload_page.dart';
import 'package:p2p_doc_sync_mobile/archive_upload_queue.dart';
import 'package:p2p_doc_sync_mobile/archive_upload_service.dart';
import 'package:p2p_doc_sync_mobile/inbound_documents.dart';

class _RealHttp extends HttpOverrides {}

final fixture = Platform.environment['TEST_ARCHIVE_UI_ROOT'];
final url = Platform.environment['TEST_ARCHIVE_UI_URL'];

class _Batch {
  final String id;
  final List<String> names;
  final List<List<int>> payloads;
  bool claimed = false;
  _Batch(this.id, this.names, this.payloads);
  Map<String, Object> metadata(String root, {bool withPaths = false}) => {
    'batchId': id,
    'source': 'share',
    'state': claimed ? 'claimed' : 'pending',
    'totalBytes': payloads.fold<int>(0, (s, p) => s + p.length),
    'files': [
      for (var i = 0; i < names.length; i++)
        {
          'displayName': names[i],
          'sizeBytes': payloads[i].length,
          'sha256': sha256.convert(payloads[i]).toString(),
          if (withPaths)
            'stagedPath':
                '$root/claimed-$id/blob-${i.toString().padLeft(2, '0')}.bin',
        },
    ],
    if (withPaths) 'uploadRoot': root,
  };
  void seed(String root) {
    Directory('$root/claimed-$id').createSync(recursive: true);
    for (var i = 0; i < names.length; i++) {
      File(
        '$root/claimed-$id/blob-${i.toString().padLeft(2, '0')}.bin',
      ).writeAsBytesSync(payloads[i]);
    }
  }
}

void main() {
  if (fixture == null || url == null) {
    test('fixture-only test requires isolated launcher', () {
      expect(fixture, isNull);
    }, skip: true);
    return;
  }
  testWidgets(
    'real archive upload page: confirmation, multiple files, conflict, resume and cancel',
    (tester) async {
      await HttpOverrides.runWithHttpOverrides(() async {
        final root = fixture!;
        final endpoint = url!;
        final alternate = Platform.environment['TEST_ARCHIVE_UI_ALT_URL']!;
        var currentEndpoint = endpoint;
        final writer = Platform.environment['TEST_ARCHIVE_UI_WRITER']!;
        final reader = Platform.environment['TEST_ARCHIVE_UI_READER']!;
        final other = Platform.environment['TEST_ARCHIVE_UI_OTHER']!;
        final admin = Platform.environment['TEST_ARCHIVE_UI_ADMIN']!;
        final stage = '$root/archive-upload';
        final journal = UploadQueueJournal(Directory('$root/journal'));
        final documents = AndroidInboundDocuments();
        final messenger =
            TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
        final payload = List<int>.generate(
          6 * 1024 * 1024,
          (i) => i % 256,
          growable: false,
        );
        final multi = _Batch(
          'a' * 32,
          ['甲 文档.bin', '乙 文档.bin'],
          [utf8.encode('original A'), utf8.encode('original B')],
        );
        final conflict = _Batch(
          'b' * 32,
          ['甲 文档.bin'],
          [utf8.encode('different')],
        );
        final interrupted = _Batch('c' * 32, ['恢复.bin'], [payload]);
        final cancelled = _Batch('d' * 32, ['取消.bin'], [payload]);
        for (final batch in [multi, conflict, interrupted, cancelled]) {
          batch.seed(stage);
        }
        var selected = multi;
        var claims = 0;
        var publications = 0;
        messenger.setMockMethodCallHandler(AndroidInboundDocuments.channel, (
          call,
        ) async {
          if (call.method == 'listBatches')
            return {
              'batches': [selected.metadata(stage)],
            };
          if (call.method == 'claimBatch') {
            if (call.arguments['batchId'] != selected.id)
              throw PlatformException(code: 'invalid');
            claims++;
            selected.claimed = true;
            return selected.metadata(stage, withPaths: true);
          }
          throw PlatformException(code: 'invalid');
        });
        addTearDown(() {
          documents.setOnChanged(null);
          messenger.setMockMethodCallHandler(
            AndroidInboundDocuments.channel,
            null,
          );
        });
        List<String> events() => File('$root/events').readAsLinesSync();
        int writes() => events().where((e) => e != 'GET').length;
        Future<void> pulse() async {
          await tester.runAsync(() async {
            await Future<void>.delayed(const Duration(milliseconds: 40));
          });
          await tester.pump(const Duration(milliseconds: 20));
        }

        Future<void> until(
          bool Function() check,
          String label, {
          int attempts = 400,
        }) async {
          for (var i = 0; i < attempts; i++) {
            await pulse();
            if (check()) return;
          }
          fail('Timed out: $label');
        }

        bool contains(String text) =>
            find.textContaining(text).evaluate().isNotEmpty;
        Future<void> tap(String label) async {
          await tester.ensureVisible(find.text(label));
          await tester.tap(find.text(label));
          await tester.pump();
        }

        Future<void> show(
          _Batch batch,
          String credential, {
          String? target,
        }) async {
          await tester.pumpWidget(const SizedBox());
          selected = batch;
          currentEndpoint = target ?? endpoint;
          final session = await tester.runAsync(
            () =>
                ArchiveApiClient(
                  baseUrl: currentEndpoint,
                  authToken: credential,
                ).getSession(),
          );
          final allowed = archiveUploadAllowed(session);
          await tester.pumpWidget(
            MaterialApp(
              home: ArchiveUploadPage(
                documents: documents,
                journal: journal,
                service:
                    allowed
                        ? ArchiveUploadService(
                          baseUrl: currentEndpoint,
                          authToken: credential,
                        )
                        : null,
                target: allowed ? currentEndpoint : null,
                initialFolder: '测试',
                isCurrent: () => allowed,
                onPublished: () => publications++,
              ),
            ),
          );
          await until(
            () => contains(batch.names.first),
            'inbound queue loaded',
          );
        }

        Future<void> confirm({bool retry = false}) async {
          await tap(retry ? '核对 / 重试原任务' : '选择目标并确认');
          await until(
            () => contains('确认上传到当前 HTTPS 存档'),
            'confirmation dialog',
          );
          expect(contains(currentEndpoint), true);
          expect(contains('总计'), true);
          await tap(retry ? '确认核对 / 重试' : '确认上传');
        }

        // The actual writer session controls the page; no native claim or write
        // from read-only/admin or merely opening the shared-file confirmation.
        for (final credential in [reader, admin]) {
          await show(multi, credential);
          expect(
            tester
                .widget<FilledButton>(
                  find.widgetWithText(FilledButton, '选择目标并确认'),
                )
                .onPressed,
            isNull,
          );
        }
        expect(writes(), 0);
        expect(claims, 0);
        await show(multi, writer);
        await tap('选择目标并确认');
        await until(() => contains('确认上传到当前 HTTPS 存档'), 'confirmation shown');
        expect(contains('测试/甲 文档.bin'), true);
        expect(contains('测试/乙 文档.bin'), true);
        expect(writes(), 0);
        expect(claims, 0);
        await tap('取消');
        await until(
          () => !contains('确认上传到当前 HTTPS 存档'),
          'confirmation dismissed',
        );
        expect(writes(), 0);
        expect(claims, 0);
        await confirm();
        await until(() => contains('全部文件已确认上传'), 'two real files committed');
        expect(publications, 2);
        expect(claims, 1);
        expect(
          File('$root/archive/测试/甲 文档.bin').readAsStringSync(),
          'original A',
        );
        expect(
          File('$root/archive/测试/乙 文档.bin').readAsStringSync(),
          'original B',
        );
        final durable =
            jsonDecode(
                  File('$root/journal/${multi.id}.json').readAsStringSync(),
                )
                as Map;
        expect(
          (durable['entries'] as List).every((e) => e['done'] == true),
          true,
        );

        await show(conflict, writer);
        await confirm();
        await until(() => contains('远端文件已有其他内容'), 'real conflict');
        expect(
          File('$root/archive/测试/甲 文档.bin').readAsStringSync(),
          'original A',
        );
        expect(publications, 2);

        File('$root/fault').writeAsStringSync('drop');
        await show(interrupted, writer);
        await confirm();
        await until(
          () => contains('服务器确认 4194304 / 6291456'),
          'real server acknowledged 4MiB',
        );
        await until(() => contains('网络中断或超时'), 'interruption reported');
        expect(File('$root/archive/测试/恢复.bin').existsSync(), false);
        final parts =
            Directory('$root/state/upload-resume')
                .listSync()
                .whereType<File>()
                .where((f) => f.path.endsWith('.part'))
                .toList();
        expect(parts.length, 1);
        expect(parts.single.lengthSync(), 4 * 1024 * 1024);
        final prior = writes();
        // New page / journal load with a different independent device credential
        // must not send any archive upload mutation or reuse prior stage.
        await show(interrupted, other);
        final beforeWrongCredential = events().length;
        await confirm(retry: true);
        await until(
          () => contains('原上传任务的目标、凭据或内容已变化'),
          'different credential rejected',
        );
        expect(writes(), prior);
        expect(events().length, beforeWrongCredential);
        expect(parts.single.lengthSync(), 4 * 1024 * 1024);
        // Independently authorized but differently scoped origin, same real
        // server behind a second loopback listener. Refuse before any request.
        await show(interrupted, writer, target: alternate);
        final beforeWrongOrigin = events().length;
        await confirm(retry: true);
        await until(
          () => contains('原上传任务的目标、凭据或内容已变化'),
          'different origin rejected',
        );
        expect(events().length, beforeWrongOrigin);
        expect(parts.single.lengthSync(), 4 * 1024 * 1024);
        File('$root/fault').writeAsStringSync('pass');
        await show(interrupted, writer);
        final beforeResume = events().length;
        await confirm(retry: true);
        await until(() => contains('全部文件已确认上传'), 'resumed actual upload');
        final resumeEvents = events().skip(beforeResume).toList();
        expect(resumeEvents.contains('CHUNK:4194304'), true);
        expect(resumeEvents.contains('CHUNK:0'), false);
        expect(publications, 3);
        expect(
          sha256.convert(File('$root/archive/测试/恢复.bin').readAsBytesSync()),
          sha256.convert(payload),
        );

        File('$root/fault').writeAsStringSync('hold');
        await show(cancelled, writer);
        await confirm();
        await until(
          () => contains('服务器确认 4194304 / 6291456'),
          'actual cancel ack progress',
        );
        final beforeCancel = events().length;
        await tap('取消当前操作');
        await until(() => contains('上传已停止'), 'cancel stopped');
        expect(events().skip(beforeCancel).contains('DELETE'), true);
        expect(File('$root/archive/测试/取消.bin').existsSync(), false);
        expect(publications, 3);
        expect(
          Directory(
            '$root/state/upload-resume',
          ).listSync().whereType<File>().where((f) => f.path.endsWith('.part')),
          isEmpty,
        );
        await tester.pumpWidget(const SizedBox());
      }, _RealHttp());
    },
    timeout: const Timeout(Duration(minutes: 2)),
  );
}
