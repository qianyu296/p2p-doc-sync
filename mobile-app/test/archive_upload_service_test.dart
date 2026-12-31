import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:crypto/crypto.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/archive_upload_service.dart';

const _token =
    'a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3';
const _owner =
    'abc0123456789defABCDEF0123456789_-abc0123456789defABCDEF0123456789';
const _otherOwner =
    'deF5678901234abcABCDEF0123456789_-abc0123456789defABCDEF0123456789';
const _otherToken =
    'ABCDabcd1234567890_-ABCDabcd1234567890_-ABCDabcd1234567890_-';

final _id = 'a' * 64;
final _otherId = 'b' * 64;
const _relative = '旅行/报告 空格#%.pdf';

Future<List<int>> _body(HttpRequest request) async {
  final bytes = BytesBuilder(copy: false);
  await for (final chunk in request) {
    bytes.add(chunk);
  }
  return bytes.takeBytes();
}

Future<void> _json(HttpResponse response, Object body) async {
  response.headers.contentType = ContentType.json;
  response.write(jsonEncode(body));
  await response.close();
}

Future<void> _status(HttpResponse response, int status) async {
  response.statusCode = status;
  // Raw server messages must never appear in user-facing upload errors.
  response.write('server details that include $_token and /private/stage');
  await response.close();
}

Future<void> _drop(HttpResponse response) async {
  // Force a real lost HTTP response (request may already be processed).
  final socket = await response.detachSocket(writeHeaders: false);
  socket.destroy();
}

class _LoopbackArchive {
  final HttpServer server;
  final List<String> events = [];
  final List<Object> failures = [];
  final List<int> offsets = [];
  final List<int> lengths = [];
  final List<Map<String, dynamic>> starts = [];
  final List<int> partial = [];
  List<int>? published;
  bool pending = false;
  bool admin = false;
  bool canRead = true;
  bool canUpload = true;
  String owner = _owner;
  int? startStatus;
  int? chunkStatus;
  int? finishStatus;
  int? cancelStatus;
  bool dropStartOnce = false;
  bool dropChunkOnce = false;
  bool dropFinishOnce = false;
  bool malformedFinishOnce = false;
  bool commitOnFinish = true;
  bool oversizeStart = false;
  Map<String, dynamic>? startOverride;
  Map<String, dynamic>? chunkOverride;
  String? redirectTo;
  Completer<void>? chunkEntered;
  Completer<void>? releaseChunk;
  Completer<void>? finishEntered;
  Completer<void>? releaseFinish;
  int advertisedSize = 0;
  String advertisedDigest = '';

  _LoopbackArchive(this.server);

  static Future<_LoopbackArchive> open() async {
    final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    final fake = _LoopbackArchive(server);
    server.listen((request) async {
      try {
        await fake._handle(request);
      } catch (error) {
        // The test will assert no contract failure after the request.
        // Broken pipes from an explicitly cancelled/lost response are fine.
        if (error is! SocketException && error is! HttpException) {
          fake.failures.add(error);
        }
        try {
          request.response.statusCode = 500;
          await request.response.close();
        } catch (_) {}
      }
    });
    return fake;
  }

  String get url => 'http://127.0.0.1:${server.port}';

  ArchiveUploadService client({String token = _token}) => ArchiveUploadService(
    baseUrl: url,
    authToken: token,
    verifyTimeout: const Duration(seconds: 2),
    chunkTimeout: const Duration(seconds: 2),
    sessionTimeout: const Duration(seconds: 2),
  );

  int count(String path) => events.where((e) => e == path).length;

  Map<String, dynamic> _progress({bool completed = false}) => {
    'id': _id,
    'offset': completed ? advertisedSize : partial.length,
    'size_bytes': advertisedSize,
    'completed': completed,
  };

  Future<void> _handle(HttpRequest req) async {
    final path = req.uri.path;
    events.add(path);
    expect(
      req.headers.value(HttpHeaders.authorizationHeader),
      'Bearer $_token',
    );
    if (path == '/api/session') {
      expect(req.method, 'GET');
      await _json(req.response, {
        'admin': admin,
        'device_id': admin ? null : owner,
        'permissions': {'read': canRead, 'upload': canUpload, 'delete': false},
      });
      return;
    }
    if (path == '/api/files/upload-resume/start') {
      expect(req.method, 'POST');
      if (redirectTo != null) {
        req.response.statusCode = 302;
        req.response.headers.set('Location', redirectTo!);
        await req.response.close();
        return;
      }
      final start =
          jsonDecode(utf8.decode(await _body(req))) as Map<String, dynamic>;
      starts.add(start);
      expect(start['guarded'], true);
      expect(start['base_sha256'], isNull);
      expect(start.containsKey('expected_base_version'), isFalse);
      expect(start.containsKey('expected_base_absent'), isFalse);
      expect(start['path'], _relative);
      advertisedSize = start['size_bytes'] as int;
      advertisedDigest = start['sha256'] as String;
      if (startStatus != null) {
        await _status(req.response, startStatus!);
        return;
      }
      if (published != null) {
        if (published!.length == advertisedSize &&
            sha256.convert(published!).toString() == advertisedDigest) {
          await _json(req.response, _progress(completed: true));
        } else {
          await _status(req.response, 409);
        }
        return;
      }
      pending = true;
      if (dropStartOnce) {
        dropStartOnce = false;
        await _drop(req.response);
        return;
      }
      if (oversizeStart) {
        req.response.headers.contentType = ContentType.json;
        req.response.write(jsonEncode({'junk': 'x' * (65 * 1024)}));
        await req.response.close();
        return;
      }
      await _json(req.response, {..._progress(), ...?startOverride});
      return;
    }
    if (path == '/api/files/upload-resume/chunk/$_id') {
      expect(req.method, 'POST');
      final offset = int.parse(req.uri.queryParameters['offset']!);
      final bytes = await _body(req);
      expect(req.headers.contentLength, bytes.length);
      expect(
        req.headers.value('x-p2p-sha256'),
        sha256.convert(bytes).toString(),
      );
      expect(bytes.length, inInclusiveRange(1, archiveUploadChunkBytes));
      expect(pending, isTrue);
      expect(offset, partial.length);
      offsets.add(offset);
      lengths.add(bytes.length);
      if (chunkStatus != null) {
        await _status(req.response, chunkStatus!);
        return;
      }
      partial.addAll(bytes);
      chunkEntered?.complete();
      await releaseChunk?.future;
      if (dropChunkOnce) {
        dropChunkOnce = false;
        await _drop(req.response);
        return;
      }
      await _json(req.response, {..._progress(), ...?chunkOverride});
      return;
    }
    if (path == '/api/files/upload-resume/finish/$_id') {
      expect(req.method, 'POST');
      if (finishStatus != null) {
        await _status(req.response, finishStatus!);
        return;
      }
      expect(pending, isTrue);
      expect(partial.length, advertisedSize);
      expect(sha256.convert(partial).toString(), advertisedDigest);
      finishEntered?.complete();
      await releaseFinish?.future;
      if (commitOnFinish) {
        published = List<int>.of(partial);
        pending = false;
        partial.clear();
      }
      if (dropFinishOnce) {
        dropFinishOnce = false;
        await _drop(req.response);
        return;
      }
      if (malformedFinishOnce) {
        malformedFinishOnce = false;
        await _json(req.response, {'malformed': true});
        return;
      }
      // Server reports aggregate quota after the atomic commit.
      expect(commitOnFinish, isTrue);
      await _json(req.response, {
        'used_bytes': advertisedSize,
        'limit_bytes': archiveUploadMaxBytes,
        'warning_reached': advertisedSize / archiveUploadMaxBytes >= 0.90,
        'is_full': advertisedSize == archiveUploadMaxBytes,
      });
      return;
    }
    if (path == '/api/upload-resume/$_id') {
      expect(req.method, 'DELETE');
      if (cancelStatus != null) {
        await _status(req.response, cancelStatus!);
        return;
      }
      req.response.statusCode = pending ? 204 : 404;
      pending = false;
      partial.clear();
      await req.response.close();
      return;
    }
    fail('Unexpected endpoint: $path');
  }
}

Matcher _failure(
  ArchiveUploadFailureKind kind, {
  bool? uncertain,
  ArchiveUploadCleanup? cleanup,
}) {
  var matcher = isA<ArchiveUploadFailure>().having((e) => e.kind, 'kind', kind);
  if (uncertain != null) {
    matcher = matcher.having(
      (e) => e.mayHaveCommitted,
      'mayHaveCommitted',
      uncertain,
    );
  }
  if (cleanup != null) {
    matcher = matcher.having((e) => e.cleanup, 'cleanup', cleanup);
  }
  return throwsA(matcher);
}

void main() {
  late Directory temp;
  late Directory stage;
  late _LoopbackArchive archive;
  late ArchiveUploadService service;
  late File source;

  setUp(() async {
    temp = await Directory.systemTemp.createTemp('archive-upload-test-');
    stage = await Directory('${temp.path}/archive-upload').create();
    source = File('${stage.path}/snapshot.bin');
    await source.writeAsBytes([1, 2, 3, 4, 5]);
    archive = await _LoopbackArchive.open();
    service = archive.client();
  });
  tearDown(() async {
    final chunk = archive.releaseChunk;
    final finish = archive.releaseFinish;
    if (chunk != null && !chunk.isCompleted) chunk.complete();
    if (finish != null && !finish.isCompleted) finish.complete();
    await archive.server.close(force: true);
    await temp.delete(recursive: true);
    expect(archive.failures, isEmpty);
  });

  Future<ArchiveUploadJob> prepare() => service.prepareUpload(
    stagedFile: source,
    uploadRoot: stage,
    relativePath: _relative,
  );

  test(
    'portable path policy accepts UTF-8, refuses escapes and unsafe aliases',
    () {
      expect(validArchiveUploadPath(_relative), isTrue);
      for (final name in [
        '',
        '/absolute',
        '../gone',
        'dir/../escape',
        'dir//file',
        'dir/.',
        r'folder\file',
        r'C:\escape',
        'name:alt',
        'CON.txt',
        'aux .pdf',
        'LPT¹',
        'name.',
        'name ',
        '.p2p-stage-x',
        'x\u0000y',
        '中' * 86,
      ]) {
        expect(validArchiveUploadPath(name), isFalse, reason: name);
      }
    },
  );

  test(
    'remote plaintext and non-private source rejected; no mutation',
    () async {
      expect(
        () => ArchiveUploadService(
          baseUrl: 'http://192.168.2.3',
          authToken: _token,
        ),
        _failure(ArchiveUploadFailureKind.invalidTarget),
      );
      final external = await File('${temp.path}/outside').writeAsBytes([1]);
      await expectLater(
        service.prepareUpload(
          stagedFile: external,
          uploadRoot: stage,
          relativePath: _relative,
        ),
        _failure(ArchiveUploadFailureKind.invalidSource),
      );
      final link = await Link('${stage.path}/link').create(external.path);
      await expectLater(
        service.prepareUpload(
          stagedFile: File(link.path),
          uploadRoot: stage,
          relativePath: _relative,
        ),
        _failure(ArchiveUploadFailureKind.invalidSource),
      );
      expect(archive.starts, isEmpty);
    },
  );

  test(
    'admin, reader and upload-only credentials cannot prepare a job',
    () async {
      archive.admin = true;
      await expectLater(
        prepare(),
        _failure(ArchiveUploadFailureKind.authorization),
      );
      archive.admin = false;
      archive.canUpload = false;
      await expectLater(
        prepare(),
        _failure(ArchiveUploadFailureKind.authorization),
      );
      archive.canUpload = true;
      archive.canRead = false;
      await expectLater(
        prepare(),
        _failure(ArchiveUploadFailureKind.authorization),
      );
      expect(archive.starts, isEmpty);
    },
  );

  test(
    'same job is bound to exact owner and credential before writing',
    () async {
      final job = await prepare();
      // Even before another network call, a different credential cannot use
      // the original job, despite pointing at the same server path.
      final before = archive.events.length;
      await expectLater(
        archive.client(token: _otherToken).upload(job),
        _failure(ArchiveUploadFailureKind.authorization),
      );
      await expectLater(
        archive.client(token: _otherToken).cancelPending(job),
        _failure(ArchiveUploadFailureKind.authorization),
      );
      expect(archive.events.length, before);
      archive.owner = _otherOwner;
      await expectLater(
        service.upload(job),
        _failure(ArchiveUploadFailureKind.authorization),
      );
      expect(archive.starts, isEmpty);
    },
  );

  test(
    'whole file guarded, exact chunk length and digest, final receipt only',
    () async {
      final data = List<int>.generate(
        archiveUploadChunkBytes + 17,
        (i) => i % 256,
      );
      await source.writeAsBytes(data);
      final job = await prepare();
      final reports = <ArchiveUploadProgress>[];
      final receipt = await service.upload(job, onProgress: reports.add);
      expect(receipt.sha256, sha256.convert(data).toString());
      expect(receipt.sizeBytes, data.length);
      expect(receipt.resumedBytes, 0);
      expect(receipt.confirmedByStart, false);
      expect(receipt.quota!.usedBytes, data.length);
      expect(archive.published, data);
      expect(archive.lengths, [archiveUploadChunkBytes, 17]);
      expect(archive.offsets, [0, archiveUploadChunkBytes]);
      expect(reports.last.phase, ArchiveUploadPhase.complete);
      expect(reports.last.acknowledgedBytes, data.length);
      expect(
        reports.where((p) => p.phase == ArchiveUploadPhase.complete).length,
        1,
      );
      final requests = archive.events.length;
      expect(await service.upload(job), same(receipt));
      expect(archive.events.length, requests);
    },
  );

  test('zero-byte upload commits without a chunk', () async {
    await source.writeAsBytes([]);
    final receipt = await service.upload(await prepare());
    expect(receipt.sizeBytes, 0);
    expect(archive.offsets, isEmpty);
    expect(archive.published, isEmpty);
  });

  test('guarded conflict preserves an existing remote file', () async {
    archive.published = [99, 88, 77];
    final job = await prepare();
    await expectLater(
      service.upload(job),
      _failure(ArchiveUploadFailureKind.conflict, uncertain: false),
    );
    expect(archive.published, [99, 88, 77]);
    expect(archive.offsets, isEmpty);
    expect(archive.count('/api/files/upload-resume/finish/$_id'), 0);
  });

  test(
    'same remote bytes confirmed through start, never overwritten',
    () async {
      archive.published = [1, 2, 3, 4, 5];
      final receipt = await service.upload(await prepare());
      expect(receipt.confirmedByStart, true);
      expect(receipt.quota, isNull);
      expect(archive.offsets, isEmpty);
      expect(archive.count('/api/files/upload-resume/finish/$_id'), 0);
    },
  );

  test(
    'lost chunk ack resumes exact offset and counts only known receipts',
    () async {
      final data = List<int>.generate(
        archiveUploadChunkBytes + 21,
        (i) => i % 127,
      );
      await source.writeAsBytes(data);
      final job = await prepare();
      archive.dropChunkOnce = true;
      final initial = <ArchiveUploadProgress>[];
      await expectLater(
        service.upload(job, onProgress: initial.add),
        _failure(ArchiveUploadFailureKind.network, uncertain: false),
      );
      expect(initial.map((e) => e.acknowledgedBytes), everyElement(0));
      expect(archive.partial.length, archiveUploadChunkBytes);
      expect(archive.published, isNull);
      final retry = <ArchiveUploadProgress>[];
      final receipt = await service.upload(job, onProgress: retry.add);
      expect(receipt.resumedBytes, archiveUploadChunkBytes);
      expect(
        retry.any((p) => p.resumedBytes == archiveUploadChunkBytes),
        isTrue,
      );
      expect(archive.offsets, [0, archiveUploadChunkBytes]);
      expect(archive.starts.length, 2);
      expect(archive.starts.first, archive.starts.last);
      expect(archive.published, data);
    },
  );

  test('private saved fingerprint permits exact restart retry only', () async {
    final original = await prepare();
    archive.dropChunkOnce = true;
    await expectLater(
      service.upload(original),
      _failure(ArchiveUploadFailureKind.network),
    );
    final restartedService = archive.client();
    final restartedJob = await restartedService.prepareUpload(
      stagedFile: source,
      uploadRoot: stage,
      relativePath: _relative,
      expectedResumeFingerprint: original.resumeFingerprint,
    );
    expect(restartedJob.resumeFingerprint, original.resumeFingerprint);
    // Explicit retry after restart validates the same target and source;
    // an exact already-acked prefix need not be sent again.
    final result = await restartedService.upload(restartedJob);
    expect(result.resumedBytes, 5);
    expect(archive.published, [1, 2, 3, 4, 5]);
    expect(archive.offsets, [0]);
  });

  test(
    'cancel reconstructed stopped job never assumes absent remote work',
    () async {
      final original = await prepare();
      archive.dropStartOnce = true;
      await expectLater(
        service.upload(original),
        _failure(ArchiveUploadFailureKind.network),
      );
      final restarted = archive.client();
      final job = await restarted.prepareUpload(
        stagedFile: source,
        uploadRoot: stage,
        relativePath: _relative,
        expectedResumeFingerprint: original.resumeFingerprint,
      );
      final cancelled = await restarted.cancelPending(job);
      expect(cancelled.cleanup, ArchiveUploadCleanup.unconfirmed);
      expect(cancelled.mayHaveCommitted, true);
      expect(archive.starts.length, 1);
      expect(archive.count('/api/upload-resume/$_id'), 0);
    },
  );

  test(
    'restart binding rejects changed URL/token or malformed fingerprint before network',
    () async {
      final original = await prepare();
      final otherServer = await _LoopbackArchive.open();
      try {
        Future<ArchiveUploadJob> attempt(
          ArchiveUploadService client,
          String fingerprint,
        ) => client.prepareUpload(
          stagedFile: source,
          uploadRoot: stage,
          relativePath: _relative,
          expectedResumeFingerprint: fingerprint,
        );
        final before = archive.events.length;
        await expectLater(
          attempt(otherServer.client(), original.resumeFingerprint),
          _failure(ArchiveUploadFailureKind.resumeScopeChanged),
        );
        await expectLater(
          attempt(
            archive.client(token: _otherToken),
            original.resumeFingerprint,
          ),
          _failure(ArchiveUploadFailureKind.resumeScopeChanged),
        );
        for (final malformed in [
          '',
          'v2:${original.resumeFingerprint.substring(3)}',
          '${original.resumeFingerprint}\n',
          'v1:${'a' * 64}:${'b' * 64}',
        ]) {
          await expectLater(
            attempt(archive.client(), malformed),
            _failure(ArchiveUploadFailureKind.resumeScopeChanged),
          );
        }
        expect(archive.events.length, before);
        expect(otherServer.events, isEmpty);
        expect(otherServer.failures, isEmpty);
      } finally {
        await otherServer.server.close(force: true);
      }
    },
  );

  test(
    'restart fingerprint refuses changed path, owner or same-size content',
    () async {
      final original = await prepare();
      Future<ArchiveUploadJob> attempt(String path) =>
          archive.client().prepareUpload(
            stagedFile: source,
            uploadRoot: stage,
            relativePath: path,
            expectedResumeFingerprint: original.resumeFingerprint,
          );
      await expectLater(
        attempt('other.pdf'),
        _failure(ArchiveUploadFailureKind.resumeScopeChanged),
      );
      archive.owner = _otherOwner;
      await expectLater(
        attempt(_relative),
        _failure(ArchiveUploadFailureKind.resumeScopeChanged),
      );
      archive.owner = _owner;
      await source.writeAsBytes([6, 7, 8, 9, 0]);
      await expectLater(
        attempt(_relative),
        _failure(ArchiveUploadFailureKind.resumeScopeChanged),
      );
      expect(archive.starts, isEmpty);
    },
  );

  test(
    'source mutation in resumed prefix cannot finish a mixed file',
    () async {
      final data = List<int>.generate(
        archiveUploadChunkBytes + 10,
        (i) => i % 127,
      );
      await source.writeAsBytes(data);
      final job = await prepare();
      archive.dropChunkOnce = true;
      await expectLater(
        service.upload(job),
        _failure(ArchiveUploadFailureKind.network),
      );
      data[0] = 99;
      await source.writeAsBytes(data);
      await expectLater(
        service.upload(job),
        _failure(
          ArchiveUploadFailureKind.sourceChanged,
          cleanup: ArchiveUploadCleanup.discarded,
        ),
      );
      expect(archive.published, isNull);
      expect(archive.pending, isFalse);
      expect(archive.count('/api/files/upload-resume/finish/$_id'), 0);
    },
  );

  test(
    'same-size source mutation cannot finish; own staging removed',
    () async {
      final job = await prepare();
      await source.writeAsBytes([6, 7, 8, 9, 0]);
      await expectLater(
        service.upload(job),
        _failure(
          ArchiveUploadFailureKind.sourceChanged,
          cleanup: ArchiveUploadCleanup.discarded,
        ),
      );
      expect(archive.published, isNull);
      expect(archive.pending, isFalse);
      expect(archive.count('/api/files/upload-resume/finish/$_id'), 0);
      expect(archive.count('/api/upload-resume/$_id'), 1);
      expect(await source.exists(), isTrue);
    },
  );

  test(
    'changed source already matching remote old bytes is not marked complete',
    () async {
      final job = await prepare();
      archive.published = [1, 2, 3, 4, 5];
      await source.writeAsBytes([6, 7, 8, 9, 0]);
      await expectLater(
        service.upload(job),
        _failure(ArchiveUploadFailureKind.sourceChanged),
      );
      expect(archive.published, [1, 2, 3, 4, 5]);
      expect(archive.offsets, isEmpty);
      expect(archive.count('/api/upload-resume/$_id'), 0);
    },
  );

  test('reject malformed start receipts and oversized response', () async {
    final job = await prepare();
    for (final override in [
      {'id': '../evil'},
      {'id': '$_id\n'},
      {'offset': -1},
      {'offset': 6},
      {'size_bytes': 4},
      {'completed': true},
      {'completed': 'false'},
    ]) {
      archive.startOverride = override;
      await expectLater(
        service.upload(job),
        _failure(ArchiveUploadFailureKind.protocol),
      );
      expect(archive.offsets, isEmpty);
      expect(archive.published, isNull);
    }
    archive.startOverride = null;
    archive.oversizeStart = true;
    await expectLater(
      service.upload(job),
      _failure(ArchiveUploadFailureKind.protocol),
    );
    expect(archive.offsets, isEmpty);
    final cleanup = await service.cancelPending(job);
    expect(cleanup.cleanup, ArchiveUploadCleanup.unconfirmed);
    expect(archive.count('/api/upload-resume/$_id'), 0);
  });

  test('chunk receipt id/offset/size/completion must match', () async {
    for (final override in [
      {'id': _otherId},
      {'offset': 4},
      {'offset': 6},
      {'size_bytes': 4},
      {'completed': true},
      {'offset': '5'},
    ]) {
      final job = await prepare();
      archive.chunkOverride = override;
      final reports = <ArchiveUploadProgress>[];
      await expectLater(
        service.upload(job, onProgress: reports.add),
        _failure(ArchiveUploadFailureKind.protocol),
      );
      expect(reports.map((e) => e.acknowledgedBytes), everyElement(0));
      expect(archive.count('/api/files/upload-resume/finish/$_id'), 0);
      expect(
        await service.cancelPending(job).then((e) => e.cleanup),
        ArchiveUploadCleanup.discarded,
      );
    }
  });

  test('lost finish reconciles only with identical guarded start', () async {
    final job = await prepare();
    archive.dropFinishOnce = true;
    final reports = <ArchiveUploadProgress>[];
    final result = await service.upload(job, onProgress: reports.add);
    expect(result.confirmedByStart, true);
    expect(result.quota, isNull);
    expect(archive.published, [1, 2, 3, 4, 5]);
    expect(archive.starts.length, 2);
    expect(archive.starts[0], archive.starts[1]);
    expect(archive.count('/api/files/upload-resume/finish/$_id'), 1);
    expect(
      reports.any((p) => p.phase == ArchiveUploadPhase.reconciling),
      isTrue,
    );
    expect(reports.last.phase, ArchiveUploadPhase.complete);
  });

  test(
    'malformed successful finish reconciles through verified identical bytes',
    () async {
      archive.malformedFinishOnce = true;
      final result = await service.upload(await prepare());
      expect(result.confirmedByStart, true);
      expect(archive.starts.length, 2);
      expect(archive.count('/api/files/upload-resume/finish/$_id'), 1);
    },
  );

  test(
    'unconfirmed finish performs one probe, never repeats finish silently',
    () async {
      archive.commitOnFinish = false;
      archive.dropFinishOnce = true;
      final job = await prepare();
      await expectLater(
        service.upload(job),
        _failure(ArchiveUploadFailureKind.commitUnknown, uncertain: true),
      );
      expect(archive.starts.length, 2);
      expect(archive.count('/api/files/upload-resume/finish/$_id'), 1);
      expect(archive.published, isNull);
      archive.commitOnFinish = true;
      final result = await service.upload(job);
      expect(result.resumedBytes, 5);
      expect(archive.published, [1, 2, 3, 4, 5]);
    },
  );

  test(
    'map auth, quota, integrity, conflict and busy without leaking raw details',
    () async {
      final job = await prepare();
      for (final entry
          in <int, ArchiveUploadFailureKind>{
            401: ArchiveUploadFailureKind.authorization,
            403: ArchiveUploadFailureKind.authorization,
            409: ArchiveUploadFailureKind.conflict,
            507: ArchiveUploadFailureKind.quota,
            422: ArchiveUploadFailureKind.integrity,
            429: ArchiveUploadFailureKind.busy,
            503: ArchiveUploadFailureKind.busy,
          }.entries) {
        archive.startStatus = entry.key;
        try {
          await service.upload(job);
          fail('expected failure');
        } on ArchiveUploadFailure catch (error) {
          expect(error.kind, entry.value);
          expect(error.httpStatus, entry.key);
          expect(error.toString(), isNot(contains(_token)));
          expect(error.toString(), isNot(contains('/private/stage')));
        }
      }
      expect(archive.offsets, isEmpty);
      expect(archive.published, isNull);
    },
  );

  test(
    'explicit quota or authorization rejection at finish is not retried',
    () async {
      final job = await prepare();
      archive.finishStatus = 507;
      await expectLater(
        service.upload(job),
        _failure(ArchiveUploadFailureKind.quota, uncertain: false),
      );
      expect(archive.starts.length, 1);
      expect(archive.published, isNull);
      archive.finishStatus = 403;
      await expectLater(
        service.upload(job),
        _failure(ArchiveUploadFailureKind.authorization, uncertain: false),
      );
      expect(archive.starts.length, 2);
      expect(archive.published, isNull);
    },
  );

  test(
    'explicit cancel after interrupted chunk discards only own staging',
    () async {
      final job = await prepare();
      archive.dropChunkOnce = true;
      await expectLater(
        service.upload(job),
        _failure(ArchiveUploadFailureKind.network),
      );
      final cancelled = await service.cancelPending(job);
      expect(cancelled.cleanup, ArchiveUploadCleanup.discarded);
      expect(cancelled.mayHaveCommitted, false);
      expect(archive.published, isNull);
      expect(archive.pending, isFalse);
      expect(archive.count('/api/upload-resume/$_id'), 1);
      await expectLater(
        service.upload(job),
        _failure(ArchiveUploadFailureKind.cancelled),
      );
    },
  );

  test(
    'live cancellation closes request, cleans staging, and never completes',
    () async {
      final job = await prepare();
      final cancellation = ArchiveUploadCancellation();
      archive.chunkEntered = Completer<void>();
      archive.releaseChunk = Completer<void>();
      archive.dropChunkOnce = true;
      final reports = <ArchiveUploadProgress>[];
      final active = expectLater(
        service.upload(
          job,
          cancellation: cancellation,
          onProgress: reports.add,
        ),
        _failure(
          ArchiveUploadFailureKind.cancelled,
          uncertain: false,
          cleanup: ArchiveUploadCleanup.discarded,
        ),
      );
      await archive.chunkEntered!.future;
      cancellation.cancel();
      await active;
      archive.releaseChunk!.complete();
      expect(archive.count('/api/upload-resume/$_id'), 1);
      expect(archive.published, isNull);
      expect(
        reports.any((p) => p.phase == ArchiveUploadPhase.complete),
        isFalse,
      );
    },
  );

  test(
    'concurrent same-target tasks do not race writes or cancellation',
    () async {
      final first = await prepare();
      final second = await prepare();
      archive.chunkEntered = Completer<void>();
      archive.releaseChunk = Completer<void>();
      final active = service.upload(first);
      await archive.chunkEntered!.future;
      final before = archive.events.length;
      final alternative = archive.client();
      await expectLater(
        alternative.upload(second),
        _failure(ArchiveUploadFailureKind.busy),
      );
      await expectLater(
        alternative.cancelPending(second),
        _failure(ArchiveUploadFailureKind.busy),
      );
      expect(archive.events.length, before);
      archive.releaseChunk!.complete();
      expect((await active).sizeBytes, 5);
    },
  );

  test(
    'lost start cannot be retried merely to find stage during cancellation',
    () async {
      final job = await prepare();
      archive.dropStartOnce = true;
      await expectLater(
        service.upload(job),
        _failure(ArchiveUploadFailureKind.network),
      );
      final result = await service.cancelPending(job);
      expect(result.cleanup, ArchiveUploadCleanup.unconfirmed);
      expect(archive.starts.length, 1);
      expect(archive.count('/api/upload-resume/$_id'), 0);
    },
  );

  test(
    'cancel uncertainty after finish never claims no remote publication',
    () async {
      final job = await prepare();
      final cancellation = ArchiveUploadCancellation();
      archive.finishEntered = Completer<void>();
      archive.releaseFinish = Completer<void>();
      archive.dropFinishOnce = true;
      // Model real server's exclusive path lease while finish is in progress.
      archive.cancelStatus = 503;
      final active = expectLater(
        service.upload(job, cancellation: cancellation),
        _failure(
          ArchiveUploadFailureKind.cancelled,
          uncertain: true,
          cleanup: ArchiveUploadCleanup.unconfirmed,
        ),
      );
      await archive.finishEntered!.future;
      cancellation.cancel();
      await active;
      archive.releaseFinish!.complete();
      // No retry start merely to prove cancelled; no DELETE of published file.
      expect(archive.starts.length, 1);
      expect(archive.count('/api/upload-resume/$_id'), 1);
    },
  );

  test(
    'redirect to another origin never receives credential or body',
    () async {
      final target = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      var requests = 0;
      target.listen((r) async {
        requests++;
        await _status(r.response, 403);
      });
      try {
        archive.redirectTo = 'http://127.0.0.1:${target.port}/captured';
        await expectLater(
          service.upload(await prepare()),
          _failure(ArchiveUploadFailureKind.protocol),
        );
        expect(requests, 0);
        expect(archive.offsets, isEmpty);
      } finally {
        await target.close(force: true);
      }
    },
  );
}
