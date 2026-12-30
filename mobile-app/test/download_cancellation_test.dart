import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:ffi';
import 'package:ffi/ffi.dart';

import 'package:crypto/crypto.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/api_client.dart';
import 'package:p2p_doc_sync_mobile/download_job.dart';
import 'package:p2p_doc_sync_mobile/download_service.dart';
import 'package:p2p_doc_sync_mobile/models.dart';
import 'package:p2p_doc_sync_mobile/resume_cache_hygiene.dart';
import 'package:p2p_doc_sync_mobile/rust_bridge.dart';
import 'package:p2p_doc_sync_mobile/transfer_failure.dart';

const token =
    'a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3';
final file = FileEntry(
  relativePath: 'folder/doc.txt',
  sizeBytes: 1024,
  modifiedAt: DateTime.utc(2026),
);
Future<P2pTransferReceipt> unsupported({
  required String nodeId,
  required List<String> lanAddrs,
  String? relayUrl,
  required bool useFreshHints,
  required String token,
  required String relativePath,
  required String destPath,
}) async => throw StateError('unexpected old native call');

void header(HttpResponse response, int length, int offset) {
  response.headers.set('X-P2P-Integrity', 'sha256-trailer-v1');
  response.headers.set('X-P2P-File-Offset', '$offset');
  response.headers.set('X-P2P-Version', token);
  response.headers.set('X-P2P-File-Size', '$length');
  response.contentLength = length - offset + 32;
}

typedef _ProbeProgress = Void Function(Uint64, Uint64, Uint64, Uint8);
typedef _ProbeDownloadC =
    Pointer<Utf8> Function(
      Uint64,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<NativeFunction<_ProbeProgress>>,
    );
typedef _ProbeDownload =
    Pointer<Utf8> Function(
      int,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<NativeFunction<_ProbeProgress>>,
    );
void main() {
  // Optional real Rust cdylib probe (CI Flutter job need not build a Linux
  // native core). Use exact tested Rust library via environment argument.
  final nativePath = Platform.environment['P2P_NATIVE_CANCEL_LIB'];
  if (nativePath != null)
    test(
      'actual Rust native registry ABI returns terminal cancelled JSON',
      () async {
        final library = DynamicLibrary.open(nativePath);
        final jobs = NativeDownloadJobs.fromLibrary(library);
        final invoke = library.lookupFunction<_ProbeDownloadC, _ProbeDownload>(
          'mobile_core_p2p_download_resumable_cancellable',
        );
        final free = library.lookupFunction<
          Void Function(Pointer<Utf8>),
          void Function(Pointer<Utf8>)
        >('mobile_core_free_string');
        final dispatch = Completer<void>();
        final job = DownloadJob();
        final result = jobs.run(job, (id) async {
          await dispatch.future;
          // Registered pre-cancellation must win before any argument is read.
          final response = invoke(
            id,
            nullptr,
            nullptr,
            nullptr,
            nullptr,
            nullptr,
            nullptr,
            nullptr,
          );
          try {
            throw nativeDownloadError(
              jsonDecode(response.toDartString()) as Map<String, dynamic>,
            );
          } finally {
            free(response);
          }
        });
        final expected = expectLater(
          result,
          throwsA(
            isA<TransferCancelled>().having(
              (e) => e.cleanupFailed,
              'cleanupFailed',
              false,
            ),
          ),
        );
        expect(job.requestCancel(), isTrue);
        dispatch.complete();
        await expected;
      },
    );
  test(
    'preexisting destination sentinel refused before any route even if cancelled',
    () async {
      final root = await Directory.systemTemp.createTemp('existing-target-');
      addTearDown(() => root.delete(recursive: true));
      final destination = File('${root.path}/sentinel');
      await destination.writeAsString('caller-owned');
      var attempts = 0;
      for (final cancelled in [false, true]) {
        final job = DownloadJob();
        if (cancelled) job.requestCancel();
        await expectLater(
          downloadWithFallback(
            routes: [
              const DownloadCandidate('LanDirect', nodeId: 'pc'),
              const DownloadCandidate('ServerArchive'),
            ],
            file: file,
            destPath: destination.path,
            archive: null,
            p2pTransfer: unsupported,
            job: job,
            onAttempt: (_) => attempts++,
          ),
          throwsA(
            cancelled ? isA<TransferCancelled>() : isA<TransferFailure>(),
          ),
        );
        expect(await destination.readAsString(), 'caller-owned');
      }
      expect(attempts, 0);
      final observerTarget = File('${root.path}/observer-sentinel');
      await expectLater(
        downloadWithFallback(
          routes: [const DownloadCandidate('LanDirect', nodeId: 'pc')],
          file: file,
          destPath: observerTarget.path,
          archive: null,
          p2pTransfer: unsupported,
          onAttempt: (_) => observerTarget.writeAsStringSync('observer-owned'),
        ),
        throwsA(isA<TransferFailure>()),
      );
      expect(await observerTarget.readAsString(), 'observer-owned');

      final link = Link('${root.path}/link');
      await link.create(destination.path);
      await expectLater(
        downloadWithFallback(
          routes: [const DownloadCandidate('LanDirect', nodeId: 'pc')],
          file: file,
          destPath: link.path,
          archive: null,
          p2pTransfer: unsupported,
        ),
        throwsA(isA<TransferFailure>()),
      );
      expect(await link.exists(), isTrue);
      expect(await destination.readAsString(), 'caller-owned');
    },
  );
  test(
    'post-publication receipt metadata failure does not fallback, delete or expose private output',
    () async {
      final root = await Directory.systemTemp.createTemp(
        'publication-metadata-',
      );
      addTearDown(() => root.delete(recursive: true));
      final destination = File('${root.path}/published');
      final job = DownloadJob();
      var attempts = 0;
      await expectLater(
        downloadWithFallback(
          routes: [
            const DownloadCandidate('LanDirect', nodeId: 'pc'),
            const DownloadCandidate('ServerArchive'),
          ],
          file: file,
          destPath: destination.path,
          archive: null,
          p2pTransfer: unsupported,
          job: job,
          onAttempt: (_) => attempts++,
          cancellableP2pTransfer: ({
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
            await File(destPath).writeAsString('native published');
            return P2pTransferReceipt(
              sizeBytes: 999,
              sha256: 'a' * 64,
            ); // inconsistent metadata
          },
        ),
        throwsA(isA<PublishedTransferFailure>()),
      );
      expect(attempts, 1);
      expect(job.requestCancel(), isFalse);
      expect(await destination.readAsString(), 'native published');
    },
  );
  test(
    'cancel at verifying progress before SHA trailer never publishes or retries',
    () async {
      final root = await Directory.systemTemp.createTemp('verify-cancel-');
      addTearDown(() => root.delete(recursive: true));
      final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      addTearDown(() => server.close(force: true));
      final bytes = List<int>.filled(65536, 1), wait = Completer<void>();
      addTearDown(() {
        if (!wait.isCompleted) wait.complete();
      });
      var calls = 0;
      server.listen((req) async {
        calls++;
        try {
          header(req.response, bytes.length, 0);
          req.response.add(bytes);
          await req.response.flush();
          await wait.future;
          await req.response.close();
        } catch (_) {}
      });
      final job = DownloadJob();
      final api = ArchiveApiClient(
        baseUrl: 'http://127.0.0.1:${server.port}',
        authToken: token,
      );
      final operation = downloadWithFallback(
        routes: [
          const DownloadCandidate('ServerArchive'),
          const DownloadCandidate('ServerArchive'),
        ],
        file: file,
        destPath: '${root.path}/done',
        archive: api,
        p2pTransfer: unsupported,
        job: job,
        onProgress: (_, progress) {
          if (progress.phase == DownloadPhase.verifying)
            expect(job.requestCancel(), isTrue);
        },
      );
      await expectLater(
        operation.timeout(const Duration(seconds: 3)),
        throwsA(isA<TransferCancelled>()),
      );
      expect(calls, 1);
      expect(await root.list().toList(), isEmpty);
      wait.complete();
    },
  );
  test(
    'HTTP cancellation terminates stalled body, clears only held scope, releases lock and does not retry',
    () async {
      final root = await Directory.systemTemp.createTemp('archive-cancel-');
      addTearDown(() => root.delete(recursive: true));
      final cache = Directory('${root.path}/archive-resume');
      await cache.create();
      final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      addTearDown(() => server.close(force: true));
      final url = 'http://127.0.0.1:${server.port}';
      final key =
          sha256
              .convert(utf8.encode(jsonEncode([url, token, file.relativePath])))
              .toString();
      final other = 'b' * 64;
      final bytes = List<int>.filled(256 * 1024, 65);
      // A legitimate resumable prefix belonging to this job.
      final prefix = File('${cache.path}/$key.part');
      await prefix.writeAsBytes(bytes.take(64 * 1024).toList());
      await File(
        '${cache.path}/$key.json',
      ).writeAsString(jsonEncode({'version': token, 'size': bytes.length}));
      final untouched = File('${cache.path}/$other.part');
      await untouched.writeAsString('untouched');
      final bodyStarted = Completer<void>();
      final serverStop = Completer<void>();
      addTearDown(() {
        if (!serverStop.isCompleted) serverStop.complete();
      });
      var calls = 0;
      server.listen((req) async {
        calls++;
        try {
          expect(req.headers.value('X-P2P-Resume-Offset'), '65536');
          header(req.response, bytes.length, 65536);
          req.response.add(bytes.sublist(65536, 131072));
          await req.response.flush();
          bodyStarted.complete();
          // No remaining data or digest, far longer than the expected cancel.
          await serverStop.future;
          await req.response.close();
        } catch (_) {}
      });
      final api = ArchiveApiClient(
        baseUrl: url,
        authToken: token,
        resumeRoot: cache,
      );
      final destination = File('${root.path}/done.txt');
      final job = DownloadJob();
      final operation = downloadWithFallback(
        routes: [
          const DownloadCandidate('ServerArchive'),
          const DownloadCandidate('ServerArchive'),
        ],
        file: file,
        destPath: destination.path,
        archive: api,
        p2pTransfer: unsupported,
        job: job,
      );
      final result = expectLater(
        operation,
        throwsA(
          isA<TransferCancelled>().having(
            (e) => e.cleanupFailed,
            'cleanupFailed',
            false,
          ),
        ),
      );
      await bodyStarted.future.timeout(const Duration(seconds: 5));
      // Allow the first body chunk to enter the receive loop before cancelling.
      await Future<void>.delayed(const Duration(milliseconds: 100));
      final elapsed = Stopwatch()..start();
      expect(job.requestCancel(), isTrue);
      expect(job.requestCancel(), isFalse);
      await result.timeout(const Duration(seconds: 3));
      expect(elapsed.elapsedMilliseconds, lessThan(3000));
      expect(calls, 1);
      expect(await destination.exists(), isFalse);
      expect(await prefix.exists(), isFalse);
      expect(await File('${cache.path}/$key.json').exists(), isFalse);
      expect(await untouched.readAsString(), 'untouched');
      final lease = await ArchiveResumeLease.acquire(
        cache,
        key,
        maintain: false,
      );
      await lease.release(requireClose: true);
      serverStop.complete();
    },
  );

  test(
    'HTTP cancellation before any headers closes the real request',
    () async {
      final root = await Directory.systemTemp.createTemp('header-cancel-');
      addTearDown(() => root.delete(recursive: true));
      final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      addTearDown(() => server.close(force: true));
      final request = Completer<void>(), stop = Completer<void>();
      addTearDown(() {
        if (!stop.isCompleted) stop.complete();
      });
      server.listen((req) async {
        request.complete();
        await stop.future;
        try {
          await req.response.close();
        } catch (_) {}
      });
      final api = ArchiveApiClient(
        baseUrl: 'http://127.0.0.1:${server.port}',
        authToken: token,
      );
      final job = DownloadJob();
      final operation = api.downloadFileWithProgress(
        'doc',
        '${root.path}/done',
        job: job,
      );
      final result = expectLater(
        operation,
        throwsA(
          isA<TransferCancelled>().having(
            (e) => e.cleanupFailed,
            'cleanupFailed',
            false,
          ),
        ),
      );
      await request.future.timeout(const Duration(seconds: 5));
      expect(job.requestCancel(), isTrue);
      await result.timeout(const Duration(seconds: 3));
      expect(await root.list().toList(), isEmpty);
      stop.complete();
    },
  );

  test(
    'publication wins late cancellation and reports truthful archive resumed bytes and per-route time',
    () async {
      final root = await Directory.systemTemp.createTemp('publish-wins-');
      addTearDown(() => root.delete(recursive: true));
      final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      addTearDown(() => server.close(force: true));
      final bytes = List<int>.filled(100, 65),
          url = 'http://127.0.0.1:${server.port}';
      final cache = Directory('${root.path}/archive-resume');
      await cache.create();
      final key =
          sha256
              .convert(utf8.encode(jsonEncode([url, token, file.relativePath])))
              .toString();
      await File(
        '${cache.path}/$key.part',
      ).writeAsBytes(bytes.take(60).toList());
      await File(
        '${cache.path}/$key.json',
      ).writeAsString(jsonEncode({'version': token, 'size': 100}));
      server.listen((req) async {
        expect(req.headers.value('X-P2P-Resume-Offset'), '60');
        header(req.response, 100, 60);
        req.response.add(bytes.sublist(60));
        req.response.add(sha256.convert(bytes).bytes);
        await req.response.close();
      });
      final job = DownloadJob();
      final api = ArchiveApiClient(
        baseUrl: url,
        authToken: token,
        resumeRoot: cache,
      );
      bool? late;
      final result = await downloadWithFallback(
        routes: [
          const DownloadCandidate('LanDirect', nodeId: 'pc'),
          const DownloadCandidate('ServerArchive'),
        ],
        file: file,
        destPath: '${root.path}/published',
        archive: api,
        job: job,
        p2pTransfer: ({
          required nodeId,
          required lanAddrs,
          relayUrl,
          required useFreshHints,
          required token,
          required relativePath,
          required destPath,
        }) async {
          await Future<void>.delayed(const Duration(milliseconds: 120));
          throw StateError('retry');
        },
        onProgress: (route, p) {
          if (p.phase == DownloadPhase.published) late = job.requestCancel();
        },
      );
      expect(late, isFalse);
      expect(await File('${root.path}/published').readAsBytes(), bytes);
      expect(result.archiveResumedBytes, 60);
      expect(result.sizeBytes, 100);
      expect(result.attemptElapsedMs, isNotNull);
      expect(
        result.elapsedMs - result.attemptElapsedMs!,
        greaterThanOrEqualTo(100),
      );
      expect(result.failedRoutes, ['LanDirect']);
    },
  );

  test(
    'native registration exists before worker and cancel waits for cleanup + release',
    () async {
      final events = <String>[];
      final workerExit = Completer<String>();
      final jobs = NativeDownloadJobs(
        create: () {
          events.add('create');
          return 42;
        },
        cancel: (id) {
          events.add('cancel $id');
          return 1;
        },
        release: (id) {
          events.add('release $id');
          return 1;
        },
      );
      final job = DownloadJob();
      final operation = jobs.run(job, (id) {
        events.add('worker $id');
        return workerExit.future;
      });
      final result = expectLater(operation, throwsA(isA<TransferCancelled>()));
      expect(events, ['create', 'worker 42']);
      expect(job.requestCancel(), isTrue);
      expect(events, ['create', 'worker 42', 'cancel 42']);
      workerExit.completeError(
        nativeDownloadError({'code': 'cancelled', 'error': 'SENSITIVE'}),
      );
      await result;
      expect(events, ['create', 'worker 42', 'cancel 42', 'release 42']);
    },
  );

  test(
    'native too-late cancel result preserves authoritative success; cleanup failure terminal no fallback',
    () async {
      final job = DownloadJob();
      final worker = Completer<int>();
      final registration = NativeDownloadJobs(
        create: () => 7,
        cancel: (_) => 0,
        release: (_) => 0,
      );
      final result = registration.run(job, (_) => worker.future);
      expect(job.requestCancel(), isFalse);
      worker.complete(123);
      expect(await result, 123);
      expect(job.cancelRequested, isFalse);
      final root = await Directory.systemTemp.createTemp(
        'native-cancel-terminal-',
      );
      addTearDown(() => root.delete(recursive: true));
      var attempts = 0;
      final cancelled = DownloadJob();
      final operation = downloadWithFallback(
        routes: [
          const DownloadCandidate('LanDirect', nodeId: 'pc'),
          const DownloadCandidate('ServerArchive'),
        ],
        file: file,
        destPath: '${root.path}/done',
        archive: null,
        p2pTransfer: unsupported,
        job: cancelled,
        onAttempt: (_) => attempts++,
        cancellableP2pTransfer: ({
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
          expect(job.requestCancel(), isTrue);
          throw nativeDownloadError({
            'code': 'cancel_cleanup_failed',
            'error': 'SENSITIVE',
          });
        },
      );
      await expectLater(
        operation,
        throwsA(
          isA<TransferCancelled>().having(
            (e) => e.cleanupFailed,
            'cleanupFailed',
            true,
          ),
        ),
      );
      expect(attempts, 1);
    },
  );
}
