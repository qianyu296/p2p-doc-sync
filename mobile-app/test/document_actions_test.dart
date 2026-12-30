import 'dart:async';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/document_actions.dart';
import 'package:p2p_doc_sync_mobile/download_service.dart';
import 'package:p2p_doc_sync_mobile/pairing_poll.dart';
import 'package:p2p_doc_sync_mobile/preview_page.dart';

const goodHash =
    'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
DownloadReceipt receipt({String hash = goodHash}) => DownloadReceipt(
  route: 'ServerArchive',
  sizeBytes: 5,
  elapsedMs: 1,
  sha256Hex: hash,
  failedRoutes: const [],
);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('export capability is bound to a verified receipt, not just a path', () {
    expect(
      () => VerifiedDocument.fromDownload(
        '/private/archive-resume/file',
        receipt(hash: ''),
      ),
      throwsFormatException,
    );
    final doc = VerifiedDocument.fromDownload(
      '/private/p2p-preview-a/合同 中文.pdf',
      receipt(),
    );
    expect(doc.sizeBytes, 5);
    expect(doc.sha256Hex, goodHash);
  });

  testWidgets(
    'actual preview Save and Share send verified receipt and honest save result',
    (tester) async {
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      final calls = <MethodCall>[];
      var cancelled = false, reject = false;
      messenger.setMockMethodCallHandler(AndroidDocumentActions.channel, (
        call,
      ) async {
        calls.add(call);
        if (reject) throw PlatformException(code: 'integrity');
        if (call.method == 'save') {
          if (cancelled) return {'status': 'cancelled'};
          return {
            'status': 'saved',
            'uri': 'content://media/external/downloads/7',
            'displayName': '合同 中文.pdf',
            'location': 'Downloads/DocSync',
          };
        }
        if (call.method == 'share') return 'chooser_launched';
        return null;
      });
      addTearDown(
        () => messenger.setMockMethodCallHandler(
          AndroidDocumentActions.channel,
          null,
        ),
      );
      final doc = VerifiedDocument.fromDownload(
        '/cache/p2p-preview-a/合同 中文.pdf',
        receipt(),
      );
      await tester.pumpWidget(
        MaterialApp(
          home: PreviewPage(
            title: '合同 中文.pdf',
            document: doc,
            routeLabel: '测试',
          ),
        ),
      );
      await tester.tap(find.byKey(const ValueKey('preview-save')));
      await tester.pumpAndSettle();
      expect(find.textContaining('已保存：合同 中文.pdf'), findsOneWidget);
      expect(find.textContaining('Downloads/DocSync'), findsOneWidget);
      expect(calls.single.method, 'save');
      expect(calls.single.arguments, {
        'path': doc.path,
        'size': 5,
        'sha256': goodHash,
      });
      await tester.tap(find.text('打开文件'));
      await tester.pumpAndSettle();
      expect(calls.last.method, 'openSaved');
      await tester.pump(const Duration(seconds: 5));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey('preview-share')));
      await tester.pumpAndSettle();
      expect(calls.last.method, 'share');
      expect(calls.last.arguments['sha256'], goodHash);
      expect(find.textContaining('分享成功'), findsNothing);
      cancelled = true;
      await tester.tap(find.byKey(const ValueKey('preview-save')));
      await tester.pumpAndSettle();
      expect(find.textContaining('已保存：'), findsNothing);
      reject = true;
      await tester.tap(find.byKey(const ValueKey('preview-share')));
      await tester.pumpAndSettle();
      expect(find.textContaining('完整性验证失败'), findsOneWidget);
    },
  );

  testWidgets(
    'actual listing operation menu exposes save/share without overgranting delete',
    (tester) async {
      final actions = <DocumentAction>[];
      var deletes = 0;
      Widget shell(bool allowDelete) => MaterialApp(
        home: Scaffold(
          body: DocumentOperationMenu(
            enabled: true,
            onAction: actions.add,
            onDelete:
                allowDelete
                    ? () {
                      deletes++;
                    }
                    : null,
          ),
        ),
      );
      await tester.pumpWidget(shell(false));
      await tester.tap(find.byTooltip('文件操作'));
      await tester.pumpAndSettle();
      expect(find.text('移入服务器回收站'), findsNothing);
      await tester.tap(find.text('分享'));
      await tester.pumpAndSettle();
      expect(actions, [DocumentAction.share]);
      await tester.tap(find.byTooltip('文件操作'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('保存到手机'));
      await tester.pumpAndSettle();
      expect(actions, [DocumentAction.share, DocumentAction.save]);
      await tester.pumpWidget(shell(true));
      await tester.tap(find.byTooltip('文件操作'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('移入服务器回收站'));
      await tester.pumpAndSettle();
      expect(deletes, 1);
    },
  );

  testWidgets('auto claim waits, grants, stops and does not overlap', (
    tester,
  ) async {
    final stages = [
      PairClaimOutcome.waiting,
      PairClaimOutcome.waiting,
      PairClaimOutcome.granted,
    ];
    final poll = PairClaimPoller(
      interval: const Duration(seconds: 1),
      now: () => tester.binding.clock.now(),
    );
    var calls = 0, stopped = 0;
    poll.start(
      () async => stages[calls++],
      onStopped: () {
        stopped++;
      },
    );
    for (var i = 0; i < 3; i++) await tester.pump(const Duration(seconds: 1));
    expect(calls, 3);
    expect(poll.running, isFalse);
    await tester.pump(const Duration(seconds: 10));
    expect(calls, 3);
    expect(stopped, 0);
    final pending = Completer<PairClaimOutcome>();
    poll.start(
      () {
        calls++;
        return pending.future;
      },
      onStopped: () {
        stopped++;
      },
    );
    await tester.pump(const Duration(seconds: 1));
    await tester.pump(const Duration(seconds: 10));
    expect(calls, 4); // no second request while native one still pending
    poll.stop();
    pending.complete(PairClaimOutcome.waiting);
    await tester.pump();
    await tester.pump(const Duration(seconds: 10));
    expect(calls, 4);
  });

  testWidgets(
    'transport errors and deadline bound auto claim; manual fallback remains possible',
    (tester) async {
      var calls = 0, stopCount = 0;
      final poll = PairClaimPoller(
        interval: const Duration(seconds: 1),
        now: () => tester.binding.clock.now(),
        maxErrors: 3,
      );
      poll.start(
        () async {
          calls++;
          return PairClaimOutcome.error;
        },
        onStopped: () {
          stopCount++;
        },
      );
      for (var i = 0; i < 4; i++) await tester.pump(const Duration(seconds: 1));
      expect(calls, 3);
      expect(stopCount, 1);
      expect(poll.running, isFalse);
      final expiry = PairClaimPoller(
        interval: const Duration(seconds: 1),
        now: () => tester.binding.clock.now(),
        window: const Duration(seconds: 3),
      );
      expiry.start(
        () async {
          calls++;
          return PairClaimOutcome.waiting;
        },
        onStopped: () {
          stopCount++;
        },
      );
      for (var i = 0; i < 4; i++) await tester.pump(const Duration(seconds: 1));
      expect(calls, 5);
      expect(stopCount, 2);
      expect(expiry.running, isFalse);
    },
  );
}
