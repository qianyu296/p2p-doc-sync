import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/download_job.dart';
import 'package:p2p_doc_sync_mobile/document_actions.dart';
import 'package:p2p_doc_sync_mobile/download_service.dart';
import 'package:p2p_doc_sync_mobile/main.dart';
import 'package:p2p_doc_sync_mobile/models.dart';
import 'package:p2p_doc_sync_mobile/pc_access_transport.dart';
import 'package:p2p_doc_sync_mobile/preview_page.dart';
import 'package:p2p_doc_sync_mobile/secure_credentials.dart';
import 'package:p2p_doc_sync_mobile/transfer_cancel_control.dart';
import 'package:p2p_doc_sync_mobile/trusted_peer_store.dart';
import 'package:shared_preferences/shared_preferences.dart';

const a = 'd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a';
const b = '3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c';
const ta = 'a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3';
const tb = '77mYp9GcL4Bv3Vax8rtjRz1ff1b7FwLMGUmJVJQ4A3hW756kwcM2Z';
LanQrPayload pair(String id) => LanQrPayload(
  version: 2,
  deviceName: id == a ? '家里电脑' : '办公室电脑',
  irohNodeId: id,
  lanAddrs: [id == a ? '192.168.1.10:4433' : '192.168.1.20:4433'],
  token: '',
);
FileEntry file(String path) => FileEntry(
  relativePath: path,
  sizeBytes: 100,
  modifiedAt: DateTime.utc(2026),
);
PcListingReceipt listing(String node, {String? extra}) => PcListingReceipt([
  file('same.txt'),
  file(node == a ? 'home-only.txt' : 'office-only.txt'),
  file('docs/deep.txt'),
  if (extra != null) file(extra),
], const P2pPathObservation(observedDirect: true));

class FakeWorker {
  final String node, token, path, destination;
  final DownloadJob job;
  final Completer<void> release = Completer<void>();
  FakeWorker(this.node, this.token, this.path, this.destination, this.job);
}

class ControlledPcTransport implements PcAccessTransport {
  final visits = <DownloadCandidate>[];
  final workers = <FakeWorker>[];
  Completer<PcListingReceipt>? heldListing;
  String? holdNode;
  @override
  bool get available => true;
  @override
  Future<PcListingReceipt> list(DownloadCandidate candidate) async {
    visits.add(candidate);
    expect(
      candidate.nodeId == a ? candidate.token == ta : candidate.token == tb,
      isTrue,
    );
    expect(candidate.nodeId == a || candidate.nodeId == b, isTrue);
    if (candidate.nodeId == holdNode && heldListing != null) {
      final hold = heldListing!;
      heldListing = null;
      return hold.future;
    }
    return listing(candidate.nodeId!);
  }

  @override
  P2pTransfer get transfer =>
      ({
        required nodeId,
        required lanAddrs,
        relayUrl,
        required useFreshHints,
        required token,
        required relativePath,
        required destPath,
      }) async => throw StateError('noncancellable worker must not run');
  @override
  P2pProgressTransfer? get progressTransfer => null;
  @override
  CancellableP2pTransfer get cancellableTransfer => ({
    required nodeId,
    required lanAddrs,
    relayUrl,
    required useFreshHints,
    required token,
    required relativePath,
    required destPath,
    required onProgress,
    required job,
  }) async {
    final worker = FakeWorker(nodeId, token, relativePath, destPath, job);
    workers.add(worker);
    onProgress(const DownloadProgress(32, 100, 0, DownloadPhase.receiving));
    await worker.release.future;
    if (job.cancelRequested) throw const TransferCancelled();
    final content = utf8.encode(nodeId == a ? 'home bytes' : 'office bytes');
    await File(destPath).writeAsBytes(content);
    return P2pTransferReceipt(
      sizeBytes: content.length,
      sha256: sha256.convert(content).toString(),
      transport: const P2pPathObservation(observedDirect: true),
    );
  };
}

Future<void> seedBoth() async {
  final store = TrustedPeerStore();
  await store.load();
  await store.saveApprovedPair(pair(a), ta);
  await store.saveApprovedPair(pair(b), tb);
  await store.select(a);
  store.dispose();
}

Future<void> choose(WidgetTester tester, String node) async {
  await tester.tap(find.byKey(const ValueKey('trusted-peer-selector')));
  await tester.pumpAndSettle();
  final label = node == a ? '家里电脑' : '办公室电脑';
  await tester.tap(find.text('$label · ${node.substring(0, 12)}').last);
  await tester.pump(const Duration(milliseconds: 300));
}

Future<void> drainIo(WidgetTester tester) async {
  for (var i = 0; i < 6; i++) {
    await tester.runAsync(
      () => Future<void>.delayed(const Duration(milliseconds: 50)),
    );
    await tester.pump(const Duration(milliseconds: 100));
  }
}

Future<void> reveal(
  WidgetTester tester,
  Finder finder, {
  double delta = 180,
}) async {
  if (finder.evaluate().isEmpty) {
    await tester.scrollUntilVisible(
      finder,
      delta,
      scrollable:
          find
              .descendant(
                of: find.byKey(const ValueKey("files-list")),
                matching: find.byType(Scrollable),
              )
              .first,
    );
  } else {
    await tester.ensureVisible(finder);
  }
  await tester.pumpAndSettle();
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUp(() {
    SharedPreferences.setMockInitialValues({});
    FlutterSecureStorage.setMockInitialValues({});
  });
  testWidgets(
    'actual Home migrates legacy v2 and accesses exact PC; My displays scoped details',
    (tester) async {
      tester.view.physicalSize = const Size(390, 960);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      SharedPreferences.setMockInitialValues({
        legacyPeerPreference: jsonEncode(pair(a).toJson()),
      });
      FlutterSecureStorage.setMockInitialValues({
        'trusted_peer_token_$a': ta,
        'trusted_peer_token_$b': tb,
      });
      final transport = ControlledPcTransport();
      await tester.pumpWidget(
        MaterialApp(home: HomePage(pcTransport: transport)),
      );
      await tester.pumpAndSettle();
      await reveal(tester, find.text('home-only.txt'));
      expect(find.text('home-only.txt'), findsOneWidget);
      expect(transport.visits.single.nodeId, a);
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString(legacyPeerPreference), isNull);
      expect(prefs.getString(trustedPeersPreference), isNot(contains(ta)));
      expect(await SecureCredentials.readPeerToken(b), tb);
      await tester.tap(find.text('我的').last);
      await tester.pumpAndSettle();
      expect(find.text('已配对设备 · 1 台'), findsOneWidget);
      await tester.tap(find.byKey(ValueKey('trusted-peer-$a')));
      await tester.pumpAndSettle();
      expect(find.textContaining('设备公钥：$a'), findsOneWidget);
      expect(find.textContaining(ta), findsNothing);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'actual Home A → B → A rejects stale listing; per-PC search/folder preserved at 320dp 2x',
    (tester) async {
      await seedBoth();
      tester.view.physicalSize = const Size(320, 800);
      tester.view.devicePixelRatio = 1;
      tester.platformDispatcher.textScaleFactorTestValue = 2;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      final transport = ControlledPcTransport();
      await tester.pumpWidget(
        MaterialApp(
          theme: docSyncTheme(Brightness.dark),
          home: HomePage(pcTransport: transport),
        ),
      );
      await tester.pumpAndSettle();
      // Enter PC A query and hold a refresh. Switch while it is in flight.
      final search = find.byType(TextField).first;
      await tester.ensureVisible(search);
      await tester.enterText(search, 'home');
      await tester.pumpAndSettle();
      await reveal(tester, find.text('home-only.txt'));
      expect(find.text('home-only.txt'), findsOneWidget);
      final delayed = Completer<PcListingReceipt>();
      transport.heldListing = delayed;
      transport.holdNode = a;
      await tester.tap(find.byTooltip('刷新文件'));
      await tester.pump(const Duration(milliseconds: 100));
      await tester.ensureVisible(
        find.byKey(const ValueKey('trusted-peer-selector')),
      );
      // Dropdown opening while a spinner is active must not pumpAndSettle.
      await tester.tap(find.byKey(const ValueKey('trusted-peer-selector')));
      await tester.pump(const Duration(milliseconds: 400));
      await tester.tap(find.text('办公室电脑 · ${b.substring(0, 12)}').last);
      await tester.pumpAndSettle();
      await reveal(tester, find.text('office-only.txt'));
      expect(find.text('office-only.txt'), findsOneWidget);
      expect(find.text('home-only.txt'), findsNothing);
      final officeSearch = find.byType(TextField);
      await reveal(tester, officeSearch, delta: -180);
      await tester.enterText(officeSearch, 'office');
      await tester.pumpAndSettle();
      await reveal(
        tester,
        find.byKey(const ValueKey('trusted-peer-selector')),
        delta: -180,
      );
      await choose(tester, a);
      await tester.pumpAndSettle();
      expect(
        tester.widget<TextField>(find.byType(TextField).first).controller!.text,
        'home',
      );
      delayed.complete(listing(a, extra: 'stale-home.txt'));
      await tester.pumpAndSettle();
      expect(find.text('stale-home.txt'), findsNothing);
      await reveal(tester, find.text('home-only.txt'));
      expect(find.text('home-only.txt'), findsOneWidget);
      expect(transport.visits.map((entry) => entry.nodeId), [a, a, b, a]);
      await reveal(
        tester,
        find.byKey(const ValueKey('trusted-peer-selector')),
        delta: -180,
      );
      await choose(tester, b);
      await tester.pumpAndSettle();
      await reveal(tester, find.byType(TextField));
      expect(
        tester.widget<TextField>(find.byType(TextField)).controller!.text,
        'office',
      );
      // Folder navigation is also scoped independently of query state.
      await tester.enterText(find.byType(TextField), '');
      await tester.pumpAndSettle();
      await reveal(tester, find.text('docs'));
      await tester.tap(find.text('docs'));
      await tester.pumpAndSettle();
      await reveal(tester, find.text('deep.txt'));
      await reveal(
        tester,
        find.byKey(const ValueKey('trusted-peer-selector')),
        delta: -180,
      );
      await choose(tester, a);
      await tester.pumpAndSettle();
      await reveal(tester, find.byType(TextField));
      expect(
        tester.widget<TextField>(find.byType(TextField)).controller!.text,
        'home',
      );
      await reveal(
        tester,
        find.byKey(const ValueKey('trusted-peer-selector')),
        delta: -180,
      );
      await choose(tester, b);
      await tester.pumpAndSettle();
      await reveal(tester, find.text('deep.txt'));
      expect(find.text('deep.txt'), findsOneWidget);
      expect(find.text('office-only.txt'), findsNothing);
      await tester.tap(find.text('我的').last);
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.byKey(ValueKey('trusted-peer-$b')));
      await tester.tap(find.byKey(ValueKey('trusted-peer-$b')));
      await tester.pumpAndSettle();
      expect(find.textContaining('设备公钥：$b'), findsOneWidget);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'two PCs same file pending: exact jobs and tokens, forget blocked, stale preview rejected, local-only forget',
    (tester) async {
      await seedBoth();
      tester.view.physicalSize = const Size(390, 960);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      final temp = await tester.runAsync(
        () => Directory.systemTemp.createTemp('multipc-widget-'),
      );
      addTearDown(() => temp!.delete(recursive: true));
      const pathChannel = MethodChannel('plugins.flutter.io/path_provider');
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      messenger.setMockMethodCallHandler(
        pathChannel,
        (call) async => temp!.path,
      );
      addTearDown(() => messenger.setMockMethodCallHandler(pathChannel, null));
      final transport = ControlledPcTransport();
      await tester.pumpWidget(
        MaterialApp(home: HomePage(pcTransport: transport)),
      );
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('same.txt'));
      await tester.tap(find.text('same.txt'));
      await drainIo(tester);
      expect(transport.workers.length, 1);
      expect(transport.workers.first.node, a);
      expect(transport.workers.first.token, ta);
      // Switch while the A worker is still alive, then start the identical path
      // on B. Each retains its own target and independently allocated cache.
      await tester.ensureVisible(
        find.byKey(const ValueKey('trusted-peer-selector')),
      );
      await choose(tester, b);
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('same.txt'));
      await tester.tap(find.text('same.txt'));
      await drainIo(tester);
      expect(transport.workers.length, 2);
      expect(transport.workers.last.node, b);
      expect(transport.workers.last.token, tb);
      expect(transport.workers.first.path, transport.workers.last.path);
      expect(
        transport.workers.first.destination,
        isNot(transport.workers.last.destination),
      );
      await tester.tap(find.text('我的').last);
      await tester.pumpAndSettle();
      final rePair = find.ancestor(
        of: find.text('扫码添加或重新配对'),
        matching: find.byWidgetPredicate((widget) => widget is FilledButton),
      );
      expect(tester.widget<FilledButton>(rePair).onPressed, isNull);
      await tester.ensureVisible(find.byKey(ValueKey('trusted-peer-$b')));
      await tester.tap(find.byKey(ValueKey('trusted-peer-$b')));
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.byKey(ValueKey('forget-peer-$b')));
      expect(
        tester
            .widget<OutlinedButton>(find.byKey(ValueKey('forget-peer-$b')))
            .onPressed,
        isNull,
      );
      expect(find.textContaining('尚未停止'), findsWidgets);

      await tester.tap(find.text('传输').last);
      await tester.pumpAndSettle();
      expect(find.byType(ActiveTransferCard), findsNWidgets(2));
      final homeCard = find.ancestor(
        of: find.textContaining('家里电脑 ·').first,
        matching: find.byType(ActiveTransferCard),
      );
      await tester.ensureVisible(
        find.descendant(
          of: homeCard,
          matching: find.byKey(const ValueKey('cancel-transfer')),
        ),
      );
      await tester.tap(
        find.descendant(
          of: homeCard,
          matching: find.byKey(const ValueKey('cancel-transfer')),
        ),
      );
      await tester.pump();
      expect(transport.workers.first.job.cancelRequested, isTrue);
      expect(
        find.byType(ActiveTransferCard),
        findsNWidgets(2),
      ); // not stopped yet
      // Switch B -> A before B publishes; neither old job may present a file.
      await tester.tap(find.text('文件').last);
      await tester.pumpAndSettle();
      await tester.ensureVisible(
        find.byKey(const ValueKey('trusted-peer-selector')),
      );
      await choose(tester, a);
      await tester.pumpAndSettle();
      await tester.runAsync(() async {
        transport.workers.first.release.complete();
        transport.workers.last.release.complete();
        await Future<void>.delayed(const Duration(milliseconds: 100));
      });
      await drainIo(tester);
      expect(find.byType(PreviewPage), findsNothing);
      expect(find.text('有传输失败待查看'), findsNothing);
      expect(
        await tester.runAsync(
          () => File(transport.workers.last.destination).exists(),
        ),
        isFalse,
      );
      // Forget only A after both workers ended; B remains saved but not selected.
      await tester.tap(find.text('我的').last);
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.byKey(ValueKey('trusted-peer-$a')));
      await tester.tap(find.byKey(ValueKey('trusted-peer-$a')));
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.byKey(ValueKey('forget-peer-$a')));
      expect(
        tester
            .widget<OutlinedButton>(find.byKey(ValueKey('forget-peer-$a')))
            .onPressed,
        isNotNull,
      );
      await tester.tap(find.byKey(ValueKey('forget-peer-$a')));
      await tester.pumpAndSettle();
      expect(find.textContaining('电脑端授权仍需'), findsOneWidget);
      await tester.tap(find.text('解除配对'));
      await tester.pumpAndSettle();
      expect(await SecureCredentials.readPeerToken(a), isNull);
      expect(await SecureCredentials.readPeerToken(b), tb);
      final prefs = await SharedPreferences.getInstance();
      final stored = TrustedPeerDirectory.decode(
        prefs.getString(trustedPeersPreference)!,
      );
      expect(stored.activeNodeId, isNull);
      expect(stored.peers.keys, [b]);
      expect(tester.takeException(), isNull);
    },
  );
  testWidgets('selected PC B verified result opens only its own bytes', (
    tester,
  ) async {
    await seedBoth();
    tester.view.physicalSize = const Size(390, 960);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    final temp = await tester.runAsync(
      () => Directory.systemTemp.createTemp('multipc-preview-'),
    );
    addTearDown(() => temp!.delete(recursive: true));
    const pathChannel = MethodChannel('plugins.flutter.io/path_provider');
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(pathChannel, (_) async => temp!.path);
    addTearDown(() => messenger.setMockMethodCallHandler(pathChannel, null));
    final transport = ControlledPcTransport();
    await tester.pumpWidget(
      MaterialApp(home: HomePage(pcTransport: transport)),
    );
    await tester.pumpAndSettle();
    await choose(tester, b);
    await tester.pumpAndSettle();
    await reveal(tester, find.text('same.txt'));
    await tester.tap(find.text('same.txt'));
    await drainIo(tester);
    expect(transport.workers.single.node, b);
    expect(transport.workers.single.token, tb);
    await tester.runAsync(() async {
      transport.workers.single.release.complete();
      await Future<void>.delayed(const Duration(milliseconds: 100));
    });
    await drainIo(tester);
    expect(find.byType(PreviewPage), findsOneWidget);
    final preview = tester.widget<PreviewPage>(find.byType(PreviewPage));
    expect(
      await tester.runAsync(() => File(preview.document.path).readAsString()),
      'office bytes',
    );
    expect(
      preview.document.sha256Hex,
      sha256.convert(utf8.encode('office bytes')).toString(),
    );
    expect(find.byKey(const ValueKey('preview-share')), findsOneWidget);
    expect(tester.takeException(), isNull);
  });
  testWidgets(
    'stale selected preview callbacks cannot save/share or open external app',
    (tester) async {
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      const external = MethodChannel('open_file');
      var calls = 0;
      messenger.setMockMethodCallHandler(AndroidDocumentActions.channel, (
        _,
      ) async {
        calls++;
        return 'chooser_launched';
      });
      messenger.setMockMethodCallHandler(external, (_) async {
        calls++;
        return '{"type":0,"message":"done"}';
      });
      addTearDown(
        () => messenger.setMockMethodCallHandler(
          AndroidDocumentActions.channel,
          null,
        ),
      );
      addTearDown(() => messenger.setMockMethodCallHandler(external, null));
      var current = true;
      final doc = VerifiedDocument.fromDownload(
        '/private/p2p-preview-test/合同.pdf',
        const DownloadReceipt(
          route: 'LanDirect',
          sizeBytes: 12,
          elapsedMs: 1,
          sha256Hex: ta,
          failedRoutes: [],
        ),
      );
      await tester.pumpWidget(
        MaterialApp(
          home: PreviewPage(
            title: '合同.pdf',
            document: doc,
            routeLabel: 'P2P',
            canAct: () => current,
          ),
        ),
      );
      await tester.pumpAndSettle();
      // Simulate a selection invalidation between render and callback delivery.
      current = false;
      await tester.tap(find.byKey(const ValueKey('preview-save')));
      await tester.tap(find.byKey(const ValueKey('preview-share')));
      await tester.tap(find.byTooltip('用本地应用打开'));
      await tester.tap(find.text('调用本地应用打开'));
      await tester.pumpAndSettle();
      expect(calls, 0);
      expect(tester.takeException(), isNull);
    },
  );
}
