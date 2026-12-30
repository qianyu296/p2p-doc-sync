import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/inbound_documents.dart';
import 'package:p2p_doc_sync_mobile/archive_upload_service.dart'
    show archiveUploadMaxBytes;

final _id = 'a' * 32;
final _other = 'b' * 32;
final _sha = 'c' * 64;
const _root =
    '/data/user/0/com.local.p2p_doc_sync_mobile/no_backup/archive-upload';

Map<String, Object> _file({String name = '旅行 空格.pdf', int size = 7}) => {
  'displayName': name,
  'sizeBytes': size,
  'sha256': _sha,
};

Map<String, Object> _batch({
  String? id,
  String source = 'share',
  String state = 'pending',
  int? total,
  List<Map<String, Object>>? files,
}) {
  final entries = files ?? [_file()];
  return {
    'batchId': id ?? _id,
    'source': source,
    'state': state,
    'files': entries,
    'totalBytes':
        total ??
        entries.fold<int>(0, (sum, item) => sum + (item['sizeBytes'] as int)),
  };
}

Map<String, Object> _claim({String? id, String root = _root, String? path}) {
  final batchId = id ?? _id;
  return {
    ..._batch(id: batchId, state: 'claimed'),
    'uploadRoot': root,
    'files': [
      {..._file(), 'stagedPath': path ?? '$root/claimed-$batchId/blob-00.bin'},
    ],
  };
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final bridge = AndroidInboundDocuments();
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  final calls = <MethodCall>[];
  Object? response;

  setUp(() {
    calls.clear();
    response = null;
    messenger.setMockMethodCallHandler(AndroidInboundDocuments.channel, (
      call,
    ) async {
      calls.add(call);
      return response;
    });
  });
  tearDown(() {
    bridge.setOnChanged(null);
    messenger.setMockMethodCallHandler(AndroidInboundDocuments.channel, null);
  });

  test('picker only returns pending local metadata or cancellation', () async {
    response = {'status': 'cancelled'};
    expect(await bridge.pickFiles(), isNull);
    response = {'status': 'staged', 'batch': _batch(source: 'picker')};
    final batch = (await bridge.pickFiles())!;
    expect(batch.source, InboundSource.picker);
    expect(batch.state, InboundBatchState.pending);
    expect(batch.files.single.displayName, '旅行 空格.pdf');
    expect(batch.totalBytes, 7);
    expect(calls.map((c) => c.method), ['pickFiles', 'pickFiles']);
    expect(calls.every((c) => c.arguments == null), isTrue);
  });

  test(
    'cold/warm list contains pending and claimed metadata, not paths',
    () async {
      response = {
        'batches': [
          _batch(),
          _batch(id: _other, state: 'claimed', source: 'picker'),
        ],
        'notice': 'permission',
      };
      final queue = await bridge.listBatches();
      expect(queue.batches.map((b) => b.state), [
        InboundBatchState.pending,
        InboundBatchState.claimed,
      ]);
      expect(queue.notice, 'permission');
      expect(calls.single.method, 'listBatches');
    },
  );

  test(
    'incoming change notification carries no data and refresh is caller-owned',
    () async {
      var updates = 0;
      bridge.setOnChanged(() => updates++);
      await messenger.handlePlatformMessage(
        AndroidInboundDocuments.channel.name,
        const StandardMethodCodec().encodeMethodCall(
          const MethodCall('inboundChanged'),
        ),
        (_) {},
      );
      await messenger.handlePlatformMessage(
        AndroidInboundDocuments.channel.name,
        const StandardMethodCodec().encodeMethodCall(
          const MethodCall('inboundChanged', 'untrusted payload'),
        ),
        (_) {},
      );
      expect(updates, 1);
      expect(calls, isEmpty);
    },
  );

  test(
    'only explicit claim exposes generated app-private snapshot path',
    () async {
      response = _claim();
      final claim = await bridge.claimBatch(_id);
      expect(claim.summary.state, InboundBatchState.claimed);
      expect(claim.uploadRoot.path, _root);
      expect(
        claim.files.single.stagedFile.path,
        '$_root/claimed-$_id/blob-00.bin',
      );
      expect(claim.files.single.summary.sha256, _sha);
      expect(calls.single.method, 'claimBatch');
      expect(calls.single.arguments, {'batchId': _id});
    },
  );

  test(
    'reject invalid IDs, wrong batch/root/blob and paths outside staging',
    () async {
      await expectLater(
        bridge.claimBatch('../bad'),
        throwsA(isA<InboundDocumentException>()),
      );
      expect(calls, isEmpty);
      for (final candidate in [
        _claim(id: _other),
        _claim(path: '/sdcard/Downloads/doc.pdf'),
        _claim(path: '$_root/claimed-$_other/blob-00.bin'),
        _claim(path: '$_root/claimed-$_id/manifest.json'),
        _claim(root: '$_root/../archive-upload'),
        _claim(root: '/bad/archive-upload//archive-upload'),
        _claim(root: '/not-private/other'),
        _claim(path: 'content://external/file'),
      ]) {
        response = candidate;
        await expectLater(
          bridge.claimBatch(_id),
          throwsA(isA<InboundDocumentException>()),
        );
      }
    },
  );

  test(
    'metadata parser rejects unsafe names/digest, counts, duplicates, totals or hidden paths',
    () async {
      final badFiles = <Map<String, Object>>[
        _file(name: '../escape'),
        _file(name: 'CON.txt'),
        _file(name: '.p2p-stage-abc'),
        _file(size: -1),
        _file(size: archiveUploadMaxBytes + 1),
        {..._file(), 'sha256': '$_sha\n'},
        {..._file(), 'uri': 'content://provider/x'},
        {..._file(), 'stagedPath': '/private/source'},
      ];
      for (final file in badFiles) {
        response = {
          'batches': [
            _batch(files: [file], total: 7),
          ],
          'notice': null,
        };
        await expectLater(
          bridge.listBatches(),
          throwsA(isA<InboundDocumentException>()),
        );
      }
      for (final batches in [
        [_batch(), _batch()],
        [
          _batch(files: [_file(), _file(name: '旅行 空格.PDF')]),
        ],
        [_batch(files: List.generate(17, (i) => _file(name: 'file$i.pdf')))],
        [_batch(total: 6)],
        [
          _batch(files: [_file(size: archiveUploadMaxBytes)]),
          _batch(id: _other),
        ],
        [
          {..._batch(), 'uploadRoot': _root},
        ],
        [
          {..._batch(), 'source': 'web'},
        ],
      ]) {
        response = {'batches': batches, 'notice': null};
        await expectLater(
          bridge.listBatches(),
          throwsA(isA<InboundDocumentException>()),
        );
      }
    },
  );

  test(
    'discard and claimed deletion are distinct explicit ID-only calls',
    () async {
      response = 'deleted';
      await bridge.discardPending(_id);
      await bridge.deleteClaimed(_other);
      expect(calls[0].method, 'discardPending');
      expect(calls[0].arguments, {'batchId': _id});
      expect(calls[1].method, 'deleteClaimed');
      expect(calls[1].arguments, {'batchId': _other});
      response = 'not_deleted';
      await expectLater(
        bridge.deleteClaimed(_id),
        throwsA(isA<InboundDocumentException>()),
      );
    },
  );

  test(
    'cancel requests are not passed off as complete or removed files',
    () async {
      for (final entry
          in {
            'requested': InboundCancelResult.requested,
            'already_staged': InboundCancelResult.alreadyStaged,
            'none': InboundCancelResult.none,
          }.entries) {
        response = entry.key;
        expect(await bridge.cancelImport(), entry.value);
      }
      expect(
        calls.every((c) => c.method == 'cancelImport' && c.arguments == null),
        isTrue,
      );
    },
  );

  test(
    'native exceptions and notices do not leak raw provider details',
    () async {
      messenger.setMockMethodCallHandler(AndroidInboundDocuments.channel, (
        _,
      ) async {
        throw PlatformException(
          code: 'permission',
          message: 'secret/private/content://uri',
          details: 'token',
        );
      });
      try {
        await bridge.pickFiles();
        fail('expected error');
      } on InboundDocumentException catch (error) {
        expect(error.code, 'permission');
        expect(error.toString(), isNot(contains('secret')));
        expect(error.toString(), isNot(contains('content://')));
      }
      messenger.setMockMethodCallHandler(
        AndroidInboundDocuments.channel,
        (_) async => {'batches': [], 'notice': 'secret URI'},
      );
      await expectLater(
        bridge.listBatches(),
        throwsA(isA<InboundDocumentException>()),
      );
    },
  );
}
