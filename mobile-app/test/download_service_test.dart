import 'package:p2p_doc_sync_mobile/download_job.dart';
import 'dart:io';
import 'dart:isolate';

import 'package:crypto/crypto.dart';

import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/api_client.dart';
import 'package:p2p_doc_sync_mobile/download_service.dart';
import 'package:p2p_doc_sync_mobile/models.dart';
import 'package:p2p_doc_sync_mobile/resume_cache_hygiene.dart';
import 'package:p2p_doc_sync_mobile/transfer_failure.dart';

const serverUrl = 'http://127.0.0.1:8080';
final paired = LanQrPayload(
  version: 2,
  deviceName: 'my-pc',
  irohNodeId: 'old-node',
  lanAddrs: ['192.168.0.20:4433'],
  token: 'a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3',
  serverUrl: serverUrl,
);

PeerStatus peer(String device, String node, {bool online = true}) => PeerStatus(
  deviceId: device,
  irohNodeId: node,
  online: online,
  lastSeen: DateTime.utc(2026),
  wire: 1,
  directAddrs: const ['203.0.113.10:4321'],
  relayUrl: 'https://relay.example.test/',
);

List<DownloadCandidate> routes(
  List<PeerStatus> peers, {
  LanQrPayload? pair,
  bool rustAvailable = true,
}) => planDownloadRoutes(
  rustAvailable: rustAvailable,
  paired: pair,
  onlinePeers: peers,
);

FileEntry document() => FileEntry(
  relativePath: 'folder/document.txt',
  sizeBytes: 9,
  modifiedAt: DateTime.utc(2026),
);

class FakeArchive extends ArchiveApiClient {
  FakeArchive()
    : super(
        baseUrl: serverUrl,
        authToken:
            'a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3',
      );
  int calls = 0;
  bool fail = false;
  @override
  Future<File> downloadFileWithProgress(String relativePath, String destPath, {
    void Function(DownloadProgress progress)? onProgress,
    void Function(String digest)? onVerifiedDigest,
    DownloadJob? job,
  }) async {
    calls++;
    final f = File(destPath);
    expect(
      await f.exists(),
      isFalse,
      reason: 'partial attempt must be deleted',
    );
    if (fail) throw StateError('offline');
    await f.writeAsString('from archive');
    onVerifiedDigest?.call((await sha256.bind(f.openRead()).first).toString());
    return f;
  }
}

void main() {
  test('archive cache TTL, active key and successful empty lock reclamation', () async {
    final temp = await Directory.systemTemp.createTemp('archive-prune-');
    addTearDown(() => temp.delete(recursive: true));
    final root = Directory('${temp.path}/archive-resume');
    final activeKey = List.filled(64, 'a').join();
    final staleKey = List.filled(64, 'b').join();
    final abandonedLockKey = List.filled(64, 'c').join();
    final clock = DateTime.now();
    final old = clock.subtract(const Duration(days: 8));

    final stale = await ArchiveResumeLease.acquire(root, staleKey, maintain: false);
    await stale.partial.writeAsString('stale data');
    await stale.manifest.writeAsString('{}');
    await stale.newManifest.writeAsString('{}');
    for (final f in [stale.partial, stale.manifest, stale.newManifest]) {
      await f.setLastModified(old);
    }
    await stale.release();
    final active = await ArchiveResumeLease.acquire(root, activeKey, maintain: false);
    try {
      await active.partial.writeAsString('active data');
      await active.manifest.writeAsString('{}');
      for (final f in [active.partial, active.manifest]) {
        await f.setLastModified(old);
      }
      final idleLock = File('${root.path}/$abandonedLockKey.lock');
      await idleLock.create();
      final activeLock = File('${root.path}/$activeKey.lock');
      final unknown = File('${root.path}/unknown.part');
      final outside = File('${temp.path}/verified.txt');
      await unknown.writeAsString('not cache');
      await outside.writeAsString('verified external destination');

      // Try from a separate isolate as well as the single isolate used by the
      // download UI. POSIX fcntl's process-level semantics would allow this,
      // so this regression specifically verifies the native flock approach.
      final rootPath = root.path;
      final blocked = await Isolate.run(() async {
        try {
          final second = await ArchiveResumeLease.acquire(
            Directory(rootPath), activeKey, maintain: false,
          );
          await second.release();
          return false;
        } on StateError {
          return true;
        }
      });
      expect(blocked, isTrue, reason: 'active key must exclude other isolates');
      await Isolate.run(() => ArchiveResumeLease.prune(
        Directory(rootPath), now: clock,
      ));
      expect(await stale.partial.exists(), isFalse);
      expect(await stale.manifest.exists(), isFalse);
      expect(await stale.newManifest.exists(), isFalse);
      expect(await File('${root.path}/$staleKey.lock').exists(), isFalse);
      expect(await idleLock.exists(), isFalse);
      expect(await activeLock.exists(), isTrue);
      expect(await active.partial.readAsString(), 'active data');
      expect(await active.manifest.exists(), isTrue);
      expect(await unknown.readAsString(), 'not cache');
      expect(await outside.readAsString(), 'verified external destination');

      await active.discard();
    } finally {
      await active.release();
    }
    expect(await File('${root.path}/$activeKey.lock').exists(), isFalse);
    expect(await File('${root.path}/resume-maintenance.lock').exists(), isTrue);
    final newLease = await ArchiveResumeLease.acquire(root, staleKey, maintain: false);
    try {
      expect(await newLease.partial.exists(), isFalse);
      expect(await newLease.manifest.exists(), isFalse);
    } finally {
      await newLease.release();
    }
  });

  test('archive cache evicts oldest inactive entry for capacity/count pressure', () async {
    final root = await Directory.systemTemp.createTemp('archive-cap-');
    addTearDown(() => root.delete(recursive: true));
    final now = DateTime.now();
    Future<ArchiveResumeLease> write(String letter, Duration age) async {
      final lease = await ArchiveResumeLease.acquire(
        root, List.filled(64, letter).join(), maintain: false,
      );
      await lease.partial.writeAsString('body');
      await lease.manifest.writeAsString('{}');
      await lease.partial.setLastModified(now.subtract(age));
      await lease.manifest.setLastModified(now.subtract(age));
      await lease.release();
      return lease;
    }
    final older = await write('a', const Duration(minutes: 60));
    final newer = await write('b', const Duration(minutes: 5));
    final newerSize = (await newer.partial.length()) + (await newer.manifest.length());
    await ArchiveResumeLease.prune(root, now: now, maxBytes: newerSize, maxEntries: 1);
    expect(await older.partial.exists(), isFalse);
    expect(await older.manifest.exists(), isFalse);
    expect(await newer.partial.readAsString(), 'body');
    final newest = await write('c', Duration.zero);
    await ArchiveResumeLease.prune(root, now: now, maxEntries: 1);
    expect(await newer.partial.exists(), isFalse);
    expect(await newest.partial.readAsString(), 'body');
  });

  test('archive cache refuses malformed symlink state, preserves outside data', () async {
    if (Platform.isWindows) return; // Windows runners may disallow symlinks.
    final temp = await Directory.systemTemp.createTemp('archive-symlink-');
    addTearDown(() => temp.delete(recursive: true));
    final root = Directory('${temp.path}/archive-resume');
    await root.create();
    final outside = File('${temp.path}/destination.txt');
    await outside.writeAsString('verified data');
    final key = List.filled(64, 'a').join();
    final alias = Link('${root.path}/$key.part');
    await alias.create(outside.path);
    await File('${root.path}/$key.json').writeAsString('{}');
    final idleKey = List.filled(64, 'b').join();
    final idle = await ArchiveResumeLease.acquire(root, idleKey, maintain: false);
    await idle.partial.writeAsString('abandoned');
    await idle.release();
    await ArchiveResumeLease.prune(
      root, ttl: Duration.zero, maxBytes: 0, maxEntries: 0,
    );
    expect(await idle.partial.exists(), isFalse);
    expect(await alias.exists(), isTrue);
    expect(await outside.readAsString(), 'verified data');
    await expectLater(
      ArchiveResumeLease.acquire(root, key, maintain: false),
      throwsA(isA<FileSystemException>()),
    );
    final rootLink = Link('${temp.path}/root-alias');
    await rootLink.create(root.path);
    await expectLater(
      ArchiveResumeLease.prune(Directory(rootLink.path)),
      throwsA(isA<FileSystemException>()),
    );
    expect(await outside.readAsString(), 'verified data');
  });


  test('new native P2P receipt must include a valid SHA-256 proof', () {
    expect(
      () => P2pTransferReceipt.fromJson({'size_bytes': 0}),
      throwsFormatException,
    );
    expect(
      () => P2pTransferReceipt.fromJson({'size_bytes': 0, 'sha256': 'wrong'}),
      throwsFormatException,
    );
    expect(
      P2pTransferReceipt.fromJson({'size_bytes': 0, 'sha256': paired.token})
          .sha256,
      paired.token,
    );
  });

  test('P2P resumed bytes must be a bounded part of the full file', () {
    expect(
      P2pTransferReceipt.fromJson({
        'size_bytes': 100,
        'resumed_bytes': 60,
        'sha256': paired.token,
      }).resumedBytes,
      60,
    );
    for (final value in [-1, 101, 1.5]) {
      expect(
        () => P2pTransferReceipt.fromJson({
          'size_bytes': 100,
          'resumed_bytes': value,
          'sha256': paired.token,
        }),
        throwsFormatException,
      );
    }
  });

  test(
    'real path observation labels direct, relay, mixed and unknown distinctly',
    () {
      expect(const P2pPathObservation(observedDirect: true).label, '直接 P2P');
      expect(const P2pPathObservation(observedRelay: true).label, '自建中继 P2P');
      expect(
        const P2pPathObservation(
          observedDirect: true,
          observedRelay: true,
        ).label,
        contains('切换'),
      );
      expect(const P2pPathObservation().label, contains('未确认'));
    },
  );

  test(
    'legacy online heartbeat without transport hints cannot become a WAN route',
    () {
      final legacy = PeerStatus(
        deviceId: 'my-pc',
        irohNodeId: paired.irohNodeId,
        online: true,
        lastSeen: DateTime.utc(2026),
      );
      expect(routes([legacy], pair: paired).map((r) => r.route), [
        'LanDirect',
        'ServerArchive',
      ]);
    },
  );

  test('fresh exact-identity hints first, merge LAN, then short fallback', () {
    final plan = routes([
      peer('other-pc', 'other-node'),
      peer('my-pc', 'old-node'),
    ], pair: paired);
    expect(plan.map((r) => r.route), ['WanP2p', 'LanDirect', 'ServerArchive']);
    expect(plan[0].nodeId, 'old-node');
    expect(plan[0].lanAddrs, ['203.0.113.10:4321', '192.168.0.20:4433']);
    expect(plan[0].relayUrl, 'https://relay.example.test/');
    expect(plan[0].useFreshHints, isTrue);
    expect(plan[0].token, paired.token);
    expect(plan[1].nodeId, 'old-node');
    expect(plan[1].lanAddrs, paired.lanAddrs);
    expect(plan[1].useFreshHints, isFalse);
  });

  test('paired device never falls back to an unrelated or replaced node', () {
    final plan = routes([peer('other-pc', 'other-node')], pair: paired);
    expect(plan.map((r) => r.route), ['LanDirect', 'ServerArchive']);
    final changedServer = routes([peer('my-pc', 'other-key')], pair: paired);
    expect(changedServer.map((r) => r.route), ['LanDirect', 'ServerArchive']);
  });

  test('unpaired devices may use archive only', () {
    expect(routes([peer('PC', 'node')]).map((r) => r.route), ['ServerArchive']);
    expect(routes([peer('a', 'n1'), peer('b', 'n2')]).map((r) => r.route), [
      'ServerArchive',
    ]);
    expect(
      routes([peer('PC', 'node')], rustAvailable: false).map((r) => r.route),
      ['ServerArchive'],
    );
    expect(routes([peer('PC', 'node', online: false)]).map((r) => r.route), [
      'ServerArchive',
    ]);
  });

  test('Fresh route failure attempts short LAN, cleans partial file, stops after success', () async {
    final root = await Directory.systemTemp.createTemp('p2p-route-test-');
    addTearDown(() => root.delete(recursive: true));
    final dest = await createPreviewDestination(root, 'doc.txt');
    final archive = FakeArchive();
    final attempts = <String>[];
    var p2pCalls = 0;
    final route = await downloadWithFallback(
      routes: routes([peer('my-pc', 'old-node')], pair: paired),
      file: document(),
      destPath: dest.path,
      archive: archive,
      onAttempt: attempts.add,
      p2pTransfer:
          ({
            required nodeId,
            required lanAddrs,
            String? relayUrl,
            required bool useFreshHints,
            required token,
            required relativePath,
            required destPath,
          }) async {
            p2pCalls++;
            final f = File(destPath);
            expect(await f.exists(), isFalse);
            if (p2pCalls == 1) {
              await f.writeAsString('partial');
              throw StateError('fresh route disconnected');
            }
            await f.writeAsString('from WAN');
            return P2pTransferReceipt(
              sizeBytes: await f.length(),
              sha256: (await sha256.bind(f.openRead()).first).toString(),
              transport: const P2pPathObservation(
                first: "private_relay",
                last: "private_relay",
                observedRelay: true,
                samples: 4,
              ),
            );
          },
    );
    expect(attempts, ['WanP2p', 'LanDirect']);
    expect(route.route, 'LanDirect');
    expect(route.displayLabel, '自建中继 P2P');
    expect(route.failedRoutes, ['WanP2p']);
    expect(route.sha256Hex, (await sha256.bind(dest.openRead()).first).toString());
    expect(await dest.readAsString(), 'from WAN');
    expect(archive.calls, 0);
  });

  test('two P2P failures fall back to archive with no partial file', () async {
    final root = await Directory.systemTemp.createTemp('p2p-route-test-');
    addTearDown(() => root.delete(recursive: true));
    final dest = await createPreviewDestination(root, 'doc.txt');
    final archive = FakeArchive();
    final attempts = <String>[];
    final route = await downloadWithFallback(
      routes: routes([peer('my-pc', 'old-node')], pair: paired),
      file: document(),
      destPath: dest.path,
      archive: archive,
      onAttempt: attempts.add,
      p2pTransfer:
          ({
            required nodeId,
            required lanAddrs,
            String? relayUrl,
            required bool useFreshHints,
            required token,
            required relativePath,
            required destPath,
          }) async {
            final partial = File(destPath);
            expect(await partial.exists(), isFalse);
            await partial.writeAsString('short');
            throw const TransferFailure(TransferFailureKind.integrity); // no publication receipt
          },
    );
    expect(route.route, 'ServerArchive');
    expect(route.sha256Hex, (await sha256.bind(dest.openRead()).first).toString());
    expect(route.displayLabel, '服务器 10GB 存档');
    expect(attempts, ['WanP2p', 'LanDirect', 'ServerArchive']);
    expect(await dest.readAsString(), 'from archive');
  });

  test('all failed routes leave no file to preview', () async {
    final root = await Directory.systemTemp.createTemp('p2p-route-test-');
    addTearDown(() => root.delete(recursive: true));
    final dest = await createPreviewDestination(root, 'doc.txt');
    final archive = FakeArchive()..fail = true;
    await expectLater(
      downloadWithFallback(
        routes: routes([peer('my-pc', 'old-node')], pair: paired),
        file: document(),
        destPath: dest.path,
        archive: archive,
        p2pTransfer:
            ({
              required nodeId,
              required lanAddrs,
              String? relayUrl,
              required bool useFreshHints,
              required token,
              required relativePath,
              required destPath,
            }) async {
              await File(destPath).writeAsString('partial');
              throw StateError('P2P offline');
            },
      ),
      throwsA(isA<DownloadAttemptsException>()),
    );
    expect(await dest.exists(), isFalse);
  });

  test(
    'download errors retain actionable categories but never raw native details',
    () {
      final kinds = [
        TransferFailure.native('unauthorized device token=secret').kind,
        TransferFailure.httpStatus(404).kind,
        TransferFailure.native('SHA-256 mismatch /private/source').kind,
        TransferFailure.native('P2P connection timeout at https://secret.test')
            .kind,
      ];
      final message = safeDownloadError(DownloadAttemptsException(kinds));
      expect(message, contains('授权'));
      expect(message, contains('文件不存在'));
      expect(message, contains('完整性'));
      expect(message, contains('超时'));
      expect(message, isNot(contains('secret')));
      expect(message, isNot(contains('/private/')));
    },
  );

  test(
    'same-name previews are isolated and path separators sanitized',
    () async {
      final root = await Directory.systemTemp.createTemp('p2p-route-test-');
      addTearDown(() => root.delete(recursive: true));
      final a = await createPreviewDestination(root, r'a\b.txt');
      final b = await createPreviewDestination(root, r'a\b.txt');
      expect(a.parent.path, isNot(b.parent.path));
      expect(a.path, endsWith('a_b.txt'));
    },
  );

  test(
    'HTTP archive streams binary content into an isolated completed file',
    () async {
      final root = await Directory.systemTemp.createTemp('p2p-http-test-');
      addTearDown(() => root.delete(recursive: true));
      final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      addTearDown(() => server.close(force: true));
      final chunk = List<int>.generate(65536, (i) => i % 256);
      final expected = List<int>.generate(chunk.length * 24, (i) => i % 256);
      server.listen((req) async {
        expect(
          req.headers.value('Authorization'),
          'Bearer a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3',
        );
        expect(req.uri.pathSegments.last, '中文 空格.bin');
        expect(req.uri.pathSegments[2], 'download-verified');
        req.response.headers.set('X-P2P-Integrity', 'sha256-trailer-v1');
        req.response.headers.set('X-P2P-File-Offset', '0');
        req.response.headers.set('X-P2P-Version', paired.token);
        req.response.headers.set('X-P2P-File-Size', expected.length.toString());
        req.response.contentLength = expected.length + 32;
        for (var i = 0; i < 24; i++) {
          req.response.add(chunk);
          await req.response.flush();
        }
        final digest = sha256.convert(expected).bytes;
        // Split the digest across chunks to exercise arbitrary framing.
        req.response.add(digest.sublist(0, 7));
        await req.response.flush();
        req.response.add(digest.sublist(7));
        await req.response.close();
      });
      final api = ArchiveApiClient(
        baseUrl: 'http://127.0.0.1:${server.port}',
        authToken:
            'a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3',
      );
      String? verified;
      final downloaded = await api.downloadFileWithProgress(
        'folder/中文 空格.bin',
        '${root.path}/done.bin',
        onVerifiedDigest: (digest) => verified = digest,
      );
      expect(verified, sha256.convert(expected).toString());
      expect(await downloaded.readAsBytes(), expected);
      expect(await root.list().map((entry) => entry.path).toList(), [
        downloaded.path,
      ]);
    },
  );

  test('HTTP failed and incomplete responses leave no partial destination', () async {
    final root = await Directory.systemTemp.createTemp('p2p-http-test-');
    addTearDown(() => root.delete(recursive: true));
    final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(() => server.close(force: true));
    server.listen((req) async {
      if (req.uri.path.endsWith('missing.txt')) {
        req.response.statusCode = 404;
        await req.response.close();
      } else {
        final socket = await req.response.detachSocket(writeHeaders: false);
        socket.add(
          'HTTP/1.1 200 OK\r\nX-P2P-Integrity: sha256-trailer-v1\r\nX-P2P-File-Size: 30\r\nX-P2P-File-Offset: 0\r\nX-P2P-Version: ${paired.token}\r\nContent-Length: 62\r\nConnection: close\r\n\r\nshort'
              .codeUnits,
        );
        await socket.flush();
        await socket.close();
      }
    });
    final api = ArchiveApiClient(
      baseUrl: 'http://127.0.0.1:${server.port}',
      authToken:
          'a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3',
    );
    for (final name in ['missing.txt', 'truncated.txt']) {
      final path = '${root.path}/$name';
      await expectLater(api.downloadFile(name, path), throwsA(anything));
      expect(await File(path).exists(), isFalse);
    }
    expect(await root.list().toList(), isEmpty);
  });

  test('archive rejects missing or wrong SHA-256 without overwriting old file; zero-byte verifies', () async {
    final root = await Directory.systemTemp.createTemp('p2p-http-integrity-');
    addTearDown(() => root.delete(recursive: true));
    final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(() => server.close(force: true));
    server.listen((req) async {
      final name = req.uri.pathSegments.last;
      final body = name == 'empty' ? <int>[] : 'same length'.codeUnits;
      final digest = sha256
          .convert(name == 'corrupt' ? 'other bytes'.codeUnits : body)
          .bytes;
      if (name != 'legacy') {
        req.response.headers.set('X-P2P-Integrity', 'sha256-trailer-v1');
        req.response.headers.set('X-P2P-File-Offset', '0');
        req.response.headers.set('X-P2P-Version', paired.token);
        req.response.headers.set('X-P2P-File-Size', body.length.toString());
        req.response.contentLength = body.length + 32;
      } else {
        req.response.contentLength = body.length;
      }
      req.response.add(body);
      if (name != 'legacy') req.response.add(digest);
      await req.response.close();
    });
    final api = ArchiveApiClient(
      baseUrl: 'http://127.0.0.1:${server.port}',
      authToken: paired.token,
    );
    final destination = File('${root.path}/previous');
    await destination.writeAsString('old verified bytes');
    var receiptCalls = 0;
    for (final name in ['corrupt', 'legacy']) {
      await expectLater(
        api.downloadFileWithProgress(name, destination.path,
          onVerifiedDigest: (_) {receiptCalls++;}),
        throwsFormatException,
      );
      expect(receiptCalls, 0);
      expect(await destination.readAsString(), 'old verified bytes');
    }
    final empty = await api.downloadFile('empty', '${root.path}/empty');
    expect(await empty.length(), 0);
    expect(await root.list().length, 2);
  });

  for (final scenario in [
    'resume',
    'replacement',
    'digest-only',
    'corrupt-prefix',
    'credential-change',
  ]) {
    final changeVersion = scenario == 'replacement';
    final digestOnly = scenario == 'digest-only';
    final corruptPrefix = scenario == 'corrupt-prefix';
    final credentialChange = scenario == 'credential-change';
    test('durable interrupted download: $scenario', () async {
      final root = await Directory.systemTemp.createTemp('p2p-resume-test-');
      addTearDown(() => root.delete(recursive: true));
      final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      addTearDown(() => server.close(force: true));
      final body = List<int>.generate(128 * 1024, (i) => i % 251);
      final newer = List<int>.generate(body.length, (i) => (i + 1) % 251);
      final version = sha256.convert(body).toString();
      final newVersion = sha256.convert(newer).toString();
      final calls = <int>[];
      final versions = <String?>[];
      server.listen((req) async {
        final offset = int.parse(
          req.headers.value('X-P2P-Resume-Offset') ?? '0',
        );
        calls.add(offset);
        versions.add(req.headers.value('X-P2P-Resume-Version'));
        if (calls.length == 1) {
          final socket = await req.response.detachSocket(writeHeaders: false);
          socket.add(
            ('HTTP/1.1 200 OK\r\n'
                    'X-P2P-Integrity: sha256-trailer-v1\r\n'
                    'X-P2P-File-Size: ${body.length}\r\n'
                    'X-P2P-File-Offset: 0\r\nX-P2P-Version: $version\r\n'
                    'Content-Length: ${body.length + 32}\r\nConnection: close\r\n\r\n')
                .codeUnits,
          );
          socket.add(body.sublist(0, digestOnly ? body.length : 65536));
          await socket.flush();
          // Give the receiver time to persist bytes before simulating loss.
          await Future<void>.delayed(const Duration(milliseconds: 150));
          await socket.close();
          return;
        }
        if (changeVersion && offset > 0) {
          req.response.statusCode = 409;
          await req.response.close();
          return;
        }
        final selected = changeVersion ? newer : body;
        req.response.headers.set('X-P2P-Integrity', 'sha256-trailer-v1');
        req.response.headers.set('X-P2P-File-Size', '${selected.length}');
        req.response.headers.set('X-P2P-File-Offset', '$offset');
        req.response.headers.set(
          'X-P2P-Version',
          changeVersion ? newVersion : version,
        );
        req.response.contentLength = selected.length - offset + 32;
        req.response.add(selected.sublist(offset));
        req.response.add(sha256.convert(selected).bytes);
        await req.response.close();
      });
      final cache = Directory('${root.path}/cache');
      ArchiveApiClient client({String? token}) => ArchiveApiClient(
        baseUrl: 'http://127.0.0.1:${server.port}',
        authToken: token ?? paired.token,
        resumeRoot: cache,
      );
      final old = File('${root.path}/old.txt');
      await old.writeAsString('previous valid file');
      await expectLater(
        client().downloadFile('doc', old.path),
        throwsA(anything),
      );
      expect(await old.readAsString(), 'previous valid file');
      final partial = (await cache.list().toList())
          .whereType<File>()
          .singleWhere((x) => x.path.endsWith('.part'));
      final expectedOffset = digestOnly ? body.length : 65536;
      expect(await partial.length(), expectedOffset);
      if (corruptPrefix) {
        await partial.writeAsBytes(
          List<int>.filled(expectedOffset, 255),
          flush: true,
        );
      }
      final dest = '${root.path}/new.txt';
      final progress=<DownloadProgress>[];
      final result = await client(token: credentialChange ? newVersion : null)
          .downloadFileWithProgress('doc', dest,onProgress:progress.add);
      final expectedData=changeVersion ? newer : body;
      expect(await result.readAsBytes(), expectedData);
      expect(progress,isNotEmpty);
      expect(progress.every((p)=>p.valid),isTrue);
      expect(progress.last.phase,DownloadPhase.published);
      expect(progress.last.writtenBytes,expectedData.length);
      expect(progress.last.resumedBytes,(credentialChange||changeVersion||corruptPrefix)?0:expectedOffset);
      expect(
        calls,
        credentialChange
            ? [0, 0]
            : changeVersion || corruptPrefix
            ? [0, expectedOffset, 0]
            : [0, expectedOffset],
      );
      expect(versions[1], credentialChange ? null : version);
      expect(await partial.exists(), credentialChange);
      expect(await old.readAsString(), 'previous valid file');
    });
  }
  test('oversized archive snapshot is refused before publication', () async {
    final server=await HttpServer.bind(InternetAddress.loopbackIPv4,0);
    server.listen((request) async {
      final total=10*1024*1024*1024+1;
      request.response.headers.set('X-P2P-File-Size',total.toString());
      request.response.headers.set('X-P2P-File-Offset','0');
      request.response.headers.set('X-P2P-Version',List.filled(64,'a').join());
      request.response.headers.set('X-P2P-Integrity','sha256-trailer-v1');
      request.response.add([1]);
      await request.response.close();
    });
    final root=await Directory.systemTemp.createTemp('p2p-limit-');
    final dest=File('${root.path}/previous');
    await dest.writeAsString('verified old');
    try {
      final api=ArchiveApiClient(baseUrl:'http://127.0.0.1:${server.port}',authToken:paired.token);
      await expectLater(api.downloadFile('too-large',dest.path),
        throwsA(isA<TransferFailure>().having((e)=>e.kind,'kind',TransferFailureKind.storage)));
      expect(await dest.readAsString(),'verified old');
    }finally{await server.close(force:true);await root.delete(recursive:true);}
  });

}
