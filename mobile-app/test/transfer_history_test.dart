import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/download_service.dart';
import 'package:p2p_doc_sync_mobile/models.dart';
import 'package:p2p_doc_sync_mobile/transfer_history.dart';
import 'package:p2p_doc_sync_mobile/transfer_history_widgets.dart';
import 'package:shared_preferences/shared_preferences.dart';

const digest =
    'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
final now = DateTime.utc(2026, 12, 31, 8, 14, 56);
DownloadReceipt receipt({
  String route = 'ServerArchive',
  P2pTransferReceipt? p2p,
  int size = 1024 * 1024,
}) => DownloadReceipt(
  route: route,
  sizeBytes: size,
  elapsedMs: 99000,
  sha256Hex: digest,
  failedRoutes: ['raw arbitrary route info must never persist'],
  p2p: p2p,
);

TransferHistoryRecord record({
  DateTime? time,
  int? resumed = 512 * 1024,
  int elapsed = 1000,
}) => TransferHistoryRecord.fromVerifiedReceipt(
  receipt(),
  attemptElapsedMs: elapsed,
  archiveResumedBytes: resumed,
  completedAt: time ?? now,
);

class MemoryHistory implements TransferHistoryStorage {
  String? raw;
  bool fail = false;
  Completer<void>? gate;
  final events = <String>[];
  @override
  Future<String?> read() async {
    events.add('read');
    return raw;
  }

  @override
  Future<void> write(String value) async {
    events.add('write-start');
    await gate?.future;
    if (fail) throw const TransferHistoryStorageError();
    raw = value;
    events.add('write-end');
  }

  @override
  Future<void> clear() async {
    events.add('clear');
    if (fail) throw const TransferHistoryStorageError();
    raw = null;
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  test(
    'successful attempt uses only observed path and new useful file bytes',
    () {
      final p2p = P2pTransferReceipt(
        sizeBytes: 1024 * 1024,
        sha256: digest,
        resumedBytes: 768 * 1024,
        transport: const P2pPathObservation(
          observedDirect: false,
          observedRelay: true,
          first: 'SECRET URL',
          last: 'SECRET NODE',
        ),
      );
      final saved = TransferHistoryRecord.fromVerifiedReceipt(
        receipt(route: 'LanDirect', p2p: p2p),
        attemptElapsedMs: 500,
        completedAt: now,
      );
      expect(saved.route, HistoryRoute.lanCandidate);
      expect(saved.path, HistoryPath.relay);
      expect(saved.elapsedMs, 500); // not fallback-inclusive 99,000ms
      expect(saved.newlyReceivedBytes, 256 * 1024);
      expect(saved.effectiveBytesPerSecond, 512 * 1024);
      expect(saved.completedAt, DateTime.utc(2026, 12, 31, 8, 14));
      expect(record(resumed: null).effectiveBytesPerSecond, isNull);
      expect(record(elapsed: 0).effectiveBytesPerSecond, isNull);
      expect(record(resumed: 1024 * 1024).effectiveBytesPerSecond, 0);
      expect(
        TransferHistoryRecord.fromVerifiedReceipt(
          receipt(route: 'WanP2p'),
          attemptElapsedMs: 100,
        ).path,
        HistoryPath.unknown,
      );
      expect(() => record(resumed: 1024 * 1024 + 1), throwsFormatException);
      expect(() => record(elapsed: -1), throwsFormatException);
    },
  );
  test(
    'preferences restore redacted generic stats; clear only dedicated key',
    () async {
      SharedPreferences.setMockInitialValues({
        'server_url': 'https://must-keep.invalid',
        'paired_pc': 'must keep metadata',
      });
      final store = TransferHistoryStore(now: () => now);
      await store.add(
        store.begin(),
        record(),
        sessionTitle: 'secret path /用户/文件.docx token:abc',
      );
      expect(store.entries.single.sessionTitle, contains('文件.docx'));
      final prefs = await SharedPreferences.getInstance();
      final raw = prefs.getString(transferHistoryKey)!;
      expect(raw, isNot(contains('文件')));
      expect(raw, isNot(contains('token')));
      expect(raw, isNot(contains('http')));
      expect(raw, isNot(contains(digest)));
      expect(raw, isNot(contains('raw arbitrary route')));
      expect((jsonDecode(raw)['records'].single as Map).keys.toSet(), {
        'at',
        'route',
        'path',
        'size',
        'resume',
        'elapsed',
      });
      final restored = TransferHistoryStore(now: () => now);
      await restored.load();
      expect(restored.entries.single.sessionTitle, isNull);
      expect(
        restored.entries.single.record.effectiveBytesPerSecond,
        512 * 1024,
      );
      await restored.clear();
      expect(prefs.containsKey(transferHistoryKey), isFalse);
      expect(prefs.getString('server_url'), 'https://must-keep.invalid');
      expect(prefs.getString('paired_pc'), 'must keep metadata');
      store.dispose();
      restored.dispose();
    },
  );
  test(
    'bounded to twenty and seven days; resume prunes disk as well as UI',
    () async {
      final storage = MemoryHistory();
      var clock = now;
      final store = TransferHistoryStore(storage: storage, now: () => clock);
      for (var i = 0; i < 25; i++) {
        await store.add(store.begin(), record(elapsed: i));
      }
      expect(store.entries.length, 20);
      expect(store.entries.first.record.elapsedMs, 24);
      expect(store.entries.last.record.elapsedMs, 5);
      expect((jsonDecode(storage.raw!)['records'] as List).length, 20);
      clock = clock.add(const Duration(days: 7, minutes: 1));
      await store.load();
      expect(storage.raw, isNull);
      expect(store.entries, isEmpty);
      store.dispose();
    },
  );
  test(
    'malformed rows and extras including secrets rejected and cleaned, valid rows retained',
    () async {
      final storage = MemoryHistory();
      final good = record().toJson();
      storage.raw = jsonEncode({
        'version': 1,
        'records': [
          good,
          {...good, 'path': 'https://private.invalid'},
          {...good, 'name': 'token:SECRET'},
          {...good, 'resume': -1},
          {
            ...good,
            'at':
                now.add(const Duration(days: 1)).millisecondsSinceEpoch ~/
                60000 *
                60000,
          },
          record(time: now.subtract(const Duration(days: 8))).toJson(),
        ],
      });
      final store = TransferHistoryStore(storage: storage, now: () => now);
      await store.load();
      expect(store.entries.length, 1);
      expect(storage.raw, isNot(contains('SECRET')));
      expect(storage.raw, isNot(contains('https')));
      expect((jsonDecode(storage.raw!)['records'] as List).length, 1);
      store.dispose();
      storage.raw = 'X' * 20000;
      final restored = TransferHistoryStore(storage: storage, now: () => now);
      await restored.load();
      expect(storage.raw, isNull);
      restored.dispose();
    },
  );
  test(
    'clear wins over pending durable write and rejects stale completion, new jobs work',
    () async {
      final storage = MemoryHistory();
      final store = TransferHistoryStore(storage: storage, now: () => now);
      await store.load();
      final old = store.begin();
      storage.gate = Completer<void>();
      final pending = store.add(old, record(), sessionTitle: 'old');
      await Future<void>.delayed(Duration.zero);
      expect(storage.events.last, 'write-start');
      final clearing = store.clear();
      final anotherOld = store.add(old, record(), sessionTitle: 'another old');
      final fresh = store.add(
        store.begin(),
        record(elapsed: 2000),
        sessionTitle: 'new',
      );
      storage.gate!.complete();
      expect(await pending, isFalse);
      await clearing;
      expect(await anotherOld, isFalse);
      expect(await fresh, isTrue);
      expect(storage.events, [
        'read',
        'write-start',
        'write-end',
        'clear',
        'write-start',
        'write-end',
      ]);
      expect(store.entries.single.sessionTitle, 'new');
      final records = jsonDecode(storage.raw!)['records'] as List;
      expect(records.single['elapsed'], 2000);
      store.dispose();
    },
  );
  test(
    'failed persistence is honest and does not poison serialized queue',
    () async {
      final storage = MemoryHistory(),
          store = TransferHistoryStore(
            storage: MemoryHistory(),
            now: () => now,
          );
      final live = TransferHistoryStore(storage: storage, now: () => now);
      await live.load();
      expect(await live.add(store.begin(), record()), isFalse);
      storage.fail = true;
      await expectLater(
        live.add(live.begin(), record()),
        throwsA(isA<TransferHistoryStorageError>()),
      );
      expect(live.entries, isEmpty);
      storage.fail = false;
      expect(await live.add(live.begin(), record()), isTrue);
      storage.fail = true;
      await expectLater(
        live.clear(),
        throwsA(isA<TransferHistoryStorageError>()),
      );
      expect(live.entries.length, 1);
      storage.fail = false;
      await live.clear();
      expect(live.entries, isEmpty);
      live.dispose();
      store.dispose();
    },
  );

  for (final brightness in Brightness.values) {
    testWidgets(
      'real history panel 320dp / 2x ${brightness.name}, honest units and clear',
      (tester) async {
        tester.view.physicalSize = const Size(320, 700);
        tester.view.devicePixelRatio = 1;
        tester.platformDispatcher.textScaleFactorTestValue = 2;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
        final store = TransferHistoryStore(
          storage: MemoryHistory(),
          now: () => now,
        );
        await store.add(
          store.begin(),
          record(),
          sessionTitle: '很长很长很长很长很长很长很长的文件名称.pdf',
        );
        await tester.pumpWidget(
          MaterialApp(
            theme: ThemeData(brightness: brightness),
            home: Scaffold(
              body: ListView(children: [TransferHistoryPanel(store: store)]),
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(find.text('有效平均速率：512.0 KiB/s'), findsOneWidget);
        expect(find.text('本轮新增有效数据：512.0 KiB'), findsOneWidget);
        expect(find.text('已复用续传数据：512.0 KiB'), findsOneWidget);
        expect(find.text('成功链路耗时：1.0 秒'), findsOneWidget);
        await tester.tap(find.byKey(const ValueKey('clear-transfer-history')));
        await tester.pumpAndSettle();
        await tester.tap(find.text('取消'));
        await tester.pumpAndSettle();
        expect(store.entries.length, 1);
        await tester.tap(find.byKey(const ValueKey('clear-transfer-history')));
        await tester.pumpAndSettle();
        await tester.tap(find.text('清空'));
        await tester.pumpAndSettle();
        expect(find.text('暂无已完成记录'), findsOneWidget);
        expect(store.entries, isEmpty);
        expect(tester.takeException(), isNull);
        await tester.pumpWidget(const SizedBox());
        store.dispose();
      },
    );
  }
}
