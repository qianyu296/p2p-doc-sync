import 'dart:async';
import 'dart:convert';

import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/models.dart';
import 'package:p2p_doc_sync_mobile/peer_source_scope.dart';
import 'package:p2p_doc_sync_mobile/secure_credentials.dart';
import 'package:p2p_doc_sync_mobile/trusted_peer_store.dart';
import 'package:shared_preferences/shared_preferences.dart';

const a = 'd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a';
const b = '3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c';
const c = 'fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025';
const tokenA =
    'a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3';
const tokenB = '77mYp9GcL4Bv3Vax8rtjRz1ff1b7FwLMGUmJVJQ4A3hW756kwcM2Z';
const tokenC = 'abcdef0123456789ABCDEF-ghiJKLMNopqRSTuvWXYZ_987654321';
const invite = 'this-is-only-an-invite-not-the-granted-token-1234567890';
const archiveUrl = 'https://secret-archive.example/private';

LanQrPayload payload(String id, {String? name, List<String>? addresses}) =>
    LanQrPayload(
      version: 2,
      deviceName:
          name ??
          (id == a
              ? '家里电脑'
              : id == b
              ? '办公室电脑'
              : '其他电脑'),
      irohNodeId: id,
      lanAddrs: addresses ?? ['192.168.1.10:4433', '[2001:db8::1]:4433'],
      token: invite,
      serverUrl: archiveUrl,
    );
String legacy(String id, {String? name, int version = 2}) => jsonEncode({
  ...payload(id, name: name).toJson(),
  'version': version,
  'token': invite,
});
String base32(String hex) {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
  var value = 0, bits = 0;
  final out = StringBuffer();
  for (var i = 0; i < hex.length; i += 2) {
    value = (value << 8) | int.parse(hex.substring(i, i + 2), radix: 16);
    bits += 8;
    while (bits >= 5) {
      bits -= 5;
      out.write(alphabet[value >> bits]);
      value &= (1 << bits) - 1;
    }
  }
  if (bits > 0) out.write(alphabet[value << (5 - bits)]);
  return out.toString().toLowerCase();
}

class MemoryPeers implements TrustedPeerPersistence {
  String? raw, old;
  final tokens = <String, String>{};
  final events = <String>[];
  bool failWrite = false,
      failReadback = false,
      failRemoveLegacy = false,
      failDelete = false;
  String? corruptWrite;
  Completer<void>? gate;
  bool _readFailed = false;
  @override
  Future<String?> readDirectory() async {
    events.add('read-directory');
    if (_readFailed) {
      _readFailed = false;
      throw StateError('private storage path');
    }
    return raw;
  }

  @override
  Future<void> writeDirectory(String value) async {
    events.add('write-directory');
    await gate?.future;
    if (failWrite) throw StateError('private storage path');
    raw = corruptWrite ?? value;
    if (failReadback) _readFailed = true;
  }

  @override
  Future<String?> readLegacy() async {
    events.add('read-legacy');
    return old;
  }

  @override
  Future<void> removeLegacy() async {
    events.add('remove-legacy');
    if (failRemoveLegacy) throw StateError('raw private token');
    old = null;
  }

  @override
  Future<String?> readToken(String id) async {
    events.add('read-token:$id');
    return tokens[id];
  }

  @override
  Future<void> writeToken(String id, String token) async {
    events.add('write-token:$id');
    tokens[id] = token;
  }

  @override
  Future<void> deleteToken(String id) async {
    events.add('delete-token:$id');
    if (failDelete) throw StateError('private key name');
    tokens.remove(id);
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test(
    'real prefs and existing Keystore key migrate v2 without token/url persistence',
    () async {
      SharedPreferences.setMockInitialValues({
        legacyPeerPreference: legacy(a),
        'server_url': archiveUrl,
        'unrelated': 'keep',
      });
      FlutterSecureStorage.setMockInitialValues({
        'trusted_peer_token_$a': tokenA,
        'trusted_peer_token_$b': tokenB,
        'archive_config_v1': 'unrelated protected config',
      });
      final store = TrustedPeerStore();
      addTearDown(store.dispose);
      await store.load();
      final view = store.selected!;
      expect(view.nodeId, a);
      expect(view.pairing.token, tokenA);
      expect(view.pairing.serverUrl, isNull);
      expect(store.legacyStatus, LegacyPeerStatus.migrated);
      final prefs = await SharedPreferences.getInstance();
      expect(prefs.getString(legacyPeerPreference), isNull);
      final raw = prefs.getString(trustedPeersPreference)!;
      expect(raw, contains('家里电脑'));
      expect(raw, isNot(contains(tokenA)));
      expect(raw, isNot(contains(invite)));
      expect(raw, isNot(contains(archiveUrl)));
      expect(prefs.getString('server_url'), archiveUrl);
      expect(prefs.getString('unrelated'), 'keep');
      expect(await SecureCredentials.readPeerToken(b), tokenB);
      expect(view.toString(), isNot(contains(tokenA)));
      final restored = TrustedPeerStore();
      addTearDown(restored.dispose);
      await restored.load();
      expect(restored.selected!.nodeId, a);
      expect(restored.selected!.pairing.token, tokenA);
    },
  );

  test(
    'legacy removal follows durable directory + exact token readback; interrupted write preserves all',
    () async {
      final io =
          MemoryPeers()
            ..old = legacy(a)
            ..tokens[a] = tokenA
            ..tokens[b] = tokenB
            ..failWrite = true;
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await expectLater(store.load(), throwsA(isA<TrustedPeerStoreError>()));
      expect(io.old, legacy(a));
      expect(io.raw, isNull);
      expect(io.tokens, {a: tokenA, b: tokenB});
      expect(store.selected, isNull);
      expect(io.events, isNot(contains('remove-legacy')));
      io.failWrite = false;
      io.failReadback = true;
      await expectLater(store.load(), throwsA(isA<TrustedPeerStoreError>()));
      expect(io.old, legacy(a));
      expect(io.raw, isNotNull);
      expect(io.tokens, {a: tokenA, b: tokenB});
      io.failReadback = false;
      io.events.clear();
      await store.load();
      final removed = io.events.indexOf('remove-legacy');
      expect(removed, greaterThan(io.events.indexOf('read-token:$a')));
      expect(removed, greaterThan(io.events.indexOf('read-directory')));
      expect(io.old, isNull);
      expect(store.selected!.pairing.token, tokenA);
    },
  );

  test(
    'corrupt new directory fails closed without overwriting valid legacy or deleting tokens',
    () async {
      final io =
          MemoryPeers()
            ..old = legacy(a)
            ..raw = '{corrupt'
            ..tokens[a] = tokenA
            ..tokens[b] = tokenB;
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await expectLater(store.load(), throwsA(isA<TrustedPeerStoreError>()));
      expect(store.ready, isFalse);
      expect(store.selected, isNull);
      expect(io.raw, '{corrupt');
      expect(io.old, legacy(a));
      expect(io.tokens, {a: tokenA, b: tokenB});
      expect(
        io.events.where((event) => event.startsWith('delete-token')),
        isEmpty,
      );
      expect(io.events, isNot(contains('write-directory')));
    },
  );

  test(
    'v1, missing secure token, invalid legacy address never fall back to plaintext QR',
    () async {
      for (final seed in [
        legacy(a, version: 1),
        legacy(a),
        jsonEncode({
          ...payload(a).toJson(),
          'lan_addrs': ['https://unexpected.invalid:443'],
        }),
      ]) {
        final io = MemoryPeers()..old = seed;
        final store = TrustedPeerStore(storage: io);
        addTearDown(store.dispose);
        await store.load();
        expect(store.selected, isNull);
        expect(store.peers, isEmpty);
        expect(io.old, seed);
        expect(io.raw, isNull);
        expect(
          io.events.where((event) => event.startsWith('write-token')),
          isEmpty,
        );
      }
    },
  );

  test(
    'base32 legacy alias canonicalizes same Rust 32-byte identity; no duplicate scope',
    () async {
      final alias = base32(a);
      expect(canonicalPeerNodeId(alias), a);
      expect(canonicalPeerNodeId(alias.toUpperCase()), a);
      expect(
        () => canonicalPeerNodeId('${alias.substring(0, 51)}b'),
        throwsFormatException,
      );
      expect(() => canonicalPeerNodeId('../$a'), throwsFormatException);
      final io =
          MemoryPeers()
            ..old = legacy(alias)
            ..tokens[alias] = tokenA
            ..tokens[b] = tokenB;
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await store.load();
      expect(store.selected!.nodeId, a);
      expect(store.selected!.pairing.token, tokenA);
      expect(store.directory.peers.keys, [a]);
      expect(io.tokens, {a: tokenA, b: tokenB});
      expect(
        io.events.indexOf('write-token:$a'),
        lessThan(io.events.indexOf('write-directory')),
      );
      expect(
        io.events.indexOf('remove-legacy'),
        lessThan(io.events.indexOf('delete-token:$alias')),
      );
      expect(io.old, isNull);
      await store.saveApprovedPair(payload(alias, name: '新名字'), tokenC);
      expect(store.directory.peers.keys, [a]);
      expect(io.tokens, {a: tokenC, b: tokenB});
    },
  );

  test(
    'conflicting canonical alias token untouched; interrupted alias migration resumes exact copy only',
    () async {
      final alias = base32(a);
      final conflict =
          MemoryPeers()
            ..old = legacy(alias)
            ..tokens[alias] = tokenA
            ..tokens[a] = tokenC;
      final store = TrustedPeerStore(storage: conflict);
      addTearDown(store.dispose);
      await store.load();
      expect(store.legacyStatus, LegacyPeerStatus.preservedConflict);
      expect(store.selected, isNull);
      expect(conflict.old, legacy(alias));
      expect(conflict.tokens, {alias: tokenA, a: tokenC});
      final io =
          MemoryPeers()
            ..old = legacy(alias)
            ..tokens[alias] = tokenA
            ..failRemoveLegacy = true;
      final first = TrustedPeerStore(storage: io);
      addTearDown(first.dispose);
      await first.load();
      expect(first.selected!.nodeId, a);
      expect(io.old, isNotNull);
      // Simulate canonical secure readback missing after interruption while
      // exact original alias and confirmed metadata survive.
      io.tokens.remove(a);
      io.failRemoveLegacy = false;
      final restart = TrustedPeerStore(storage: io);
      addTearDown(restart.dispose);
      await restart.load();
      expect(restart.selected!.pairing.token, tokenA);
      expect(io.tokens, {a: tokenA});
      expect(io.old, isNull);
    },
  );

  test(
    'second approved PC preserves first credential; explicit selection and re-pair scope epochs',
    () async {
      final io = MemoryPeers();
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await store.load();
      await store.saveApprovedPair(payload(a), tokenA);
      final initial = store.selected!;
      await store.saveApprovedPair(payload(b), tokenB);
      expect(io.tokens, {a: tokenA, b: tokenB});
      expect(store.peers.length, 2);
      expect(store.selected!.nodeId, b);
      expect(store.isCurrent(initial), isFalse);
      expect(store.isCredentialCurrent(initial), isTrue);
      expect(io.raw, isNot(contains(tokenA)));
      expect(io.raw, isNot(contains(tokenB)));
      expect(io.raw, isNot(contains(invite)));
      expect(io.raw, isNot(contains(archiveUrl)));
      await store.select(a);
      final selectedAgain = store.selected!;
      expect(selectedAgain.credentialGeneration, initial.credentialGeneration);
      expect(
        selectedAgain.selectionGeneration,
        isNot(initial.selectionGeneration),
      );
      expect(store.isCurrent(initial), isFalse);
      expect(selectedAgain.pairing.token, tokenA);
      await store.saveApprovedPair(payload(a), tokenC);
      expect(
        store.selected!.credentialGeneration,
        isNot(selectedAgain.credentialGeneration),
      );
      expect(store.isCredentialCurrent(selectedAgain), isFalse);
      expect(io.tokens, {a: tokenC, b: tokenB});
    },
  );

  test(
    'missing selected grant never silently selects other PC on reload',
    () async {
      final io = MemoryPeers();
      final first = TrustedPeerStore(storage: io);
      addTearDown(first.dispose);
      await first.load();
      await first.saveApprovedPair(payload(a), tokenA);
      await first.saveApprovedPair(payload(b), tokenB);
      io.tokens.remove(b);
      final restored = TrustedPeerStore(storage: io);
      addTearDown(restored.dispose);
      await restored.load();
      expect(restored.directory.activeNodeId, b);
      expect(restored.selected, isNull);
      expect(
        restored.peers
            .singleWhere((p) => p.metadata.nodeId == b)
            .credentialAvailable,
        isFalse,
      );
      await restored.select(a);
      expect(restored.selected!.pairing.token, tokenA);
    },
  );

  test(
    'approved write failure rolls back only exact target when old metadata durable; ambiguous commit retains token',
    () async {
      final io = MemoryPeers();
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await store.load();
      await store.saveApprovedPair(payload(a), tokenA);
      final old = io.raw;
      io.failWrite = true;
      await expectLater(
        store.saveApprovedPair(payload(b), tokenB),
        throwsA(isA<TrustedPeerStoreError>()),
      );
      expect(io.raw, old);
      expect(io.tokens, {a: tokenA});
      expect(store.selected, isNull);
      io.failWrite = false;
      await store.load();
      expect(store.selected!.nodeId, a);
      io.failReadback = true;
      await expectLater(
        store.saveApprovedPair(payload(b), tokenB),
        throwsA(isA<TrustedPeerStoreError>()),
      );
      expect(io.tokens, {
        a: tokenA,
        b: tokenB,
      }); // may already be referenced by committed dir
      io.failReadback = false;
      await store.load();
      // If compensation confirmed exact old dir it rolls back; here the new
      // directory was durable even though initial read-back failed.
      expect(store.selected!.nodeId, b);
      expect(store.peers.length, 2);
    },
  );

  test(
    'forget selected is local-only, removes exact target, does not switch/revoke another peer',
    () async {
      final io = MemoryPeers();
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await store.load();
      await store.saveApprovedPair(payload(a), tokenA);
      await store.saveApprovedPair(payload(b), tokenB);
      await store.select(a);
      final selected = store.selected!;
      final result = await store.forget(a);
      expect(result, ForgetPeerResult.forgottenLocally);
      expect(io.tokens, {b: tokenB});
      expect(store.directory.activeNodeId, isNull);
      expect(store.selected, isNull);
      expect(store.isCredentialCurrent(selected), isFalse);
      expect(store.directory.peers.keys, [b]);
      expect(
        io.events.where((event) => event.startsWith('delete-token')).toList(),
        ['delete-token:$a'],
      );
      await store.select(b);
      expect(store.selected!.pairing.token, tokenB);
    },
  );

  test(
    'failed local delete persists exact tombstone; restart cannot resurrect legacy, explicit retry cleans only target',
    () async {
      final io =
          MemoryPeers()
            ..old = legacy(a)
            ..tokens[a] = tokenA
            ..failRemoveLegacy = true;
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await store.load();
      await store.saveApprovedPair(payload(b), tokenB);
      await store.select(a);
      io.failDelete = true;
      expect(await store.forget(a), ForgetPeerResult.localCleanupPending);
      expect(store.directory.pendingForgets.keys, [a]);
      expect(store.directory.peers.keys, [b]);
      expect(store.selected, isNull);
      expect(io.tokens, {a: tokenA, b: tokenB});
      expect(io.old, isNotNull);
      io.failDelete = false;
      io.failRemoveLegacy = false;
      final restart = TrustedPeerStore(storage: io);
      addTearDown(restart.dispose);
      final deletedBefore =
          io.events.where((e) => e.startsWith('delete-token')).length;
      await restart.load();
      expect(restart.directory.peers.keys, [b]);
      expect(restart.directory.pendingForgets.keys, [a]);
      expect(restart.selected, isNull);
      expect(
        io.events.where((e) => e.startsWith('delete-token')).length,
        deletedBefore,
      );
      expect(
        await restart.retryForgetCleanup(a),
        ForgetPeerResult.forgottenLocally,
      );
      expect(io.tokens, {b: tokenB});
      expect(io.old, isNull);
      expect(restart.directory.pendingForgets, isEmpty);
    },
  );

  test(
    'failed metadata removal never deletes selected token, no cross-peer deletes',
    () async {
      final io = MemoryPeers();
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await store.load();
      await store.saveApprovedPair(payload(a), tokenA);
      await store.saveApprovedPair(payload(b), tokenB);
      final before = io.raw;
      io.failWrite = true;
      await expectLater(store.forget(b), throwsA(isA<TrustedPeerStoreError>()));
      expect(io.raw, before);
      expect(io.tokens, {a: tokenA, b: tokenB});
      expect(io.events.where((e) => e.startsWith('delete-token')), isEmpty);
    },
  );

  test(
    'generation-safe selected callback/cache and same-path pending registry on two PCs',
    () async {
      final io = MemoryPeers();
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await store.load();
      await store.saveApprovedPair(payload(a), tokenA);
      final cache = PeerSourceCache<String>(store),
          registry = PeerTransferRegistry<Object>(store);
      final first = store.selected!, jobA = Object();
      expect(cache.write(first, 'home listing'), isTrue);
      final keyA = registry.begin(first, 'folder/doc.txt', jobA)!;
      expect(registry.begin(first, 'folder/doc.txt', Object()), isNull);
      await store.saveApprovedPair(payload(b), tokenB);
      final second = store.selected!, jobB = Object();
      final keyB = registry.begin(second, 'folder/doc.txt', jobB)!;
      expect(keyB, isNot(keyA));
      expect(cache.read(second), isNull);
      expect(cache.write(first, 'stale callback'), isFalse);
      expect(registry.mayPresent(first, keyA, jobA), isFalse);
      expect(registry.mayPresent(second, keyB, jobB), isTrue);
      expect(cache.write(second, 'office listing'), isTrue);
      io.gate = Completer<void>();
      final switchBack = store.select(a);
      expect(store.selected, isNull);
      expect(store.isCurrent(second), isFalse);
      io.gate!.complete();
      await switchBack;
      final back = store.selected!;
      expect(cache.read(back), 'home listing');
      expect(
        registry.begin(back, 'folder/doc.txt', Object()),
        isNull,
      ); // old worker still owns key
      expect(registry.mayPresent(first, keyA, jobA), isFalse);
      expect(registry.pendingFor(a), 1);
      expect(registry.pendingFor(b), 1);
      expect(registry.finish(keyA, Object()), isFalse);
      expect(registry.finish(keyA, jobA), isTrue);
      final newJob = Object(),
          newKey = registry.begin(back, 'folder/doc.txt', newJob)!;
      expect(newKey, keyA);
      expect(
        registry.finish(keyA, jobA),
        isFalse,
      ); // stale finally cannot remove new same-key worker
      expect(registry.mayPresent(back, newKey, newJob), isTrue);
      await store.saveApprovedPair(payload(a), tokenC);
      expect(cache.read(store.selected!), isNull);
      expect(registry.mayPresent(back, newKey, newJob), isFalse);
      expect(
        () => PeerTransferKey.fromSnapshot(store.selected!, '../secret'),
        throwsFormatException,
      );
      expect(newKey.toString(), isNot(contains('folder/doc.txt')));
    },
  );

  test(
    'strict schema rejects duplicate/cross-identity alias, unknown secret fields, corrupted active ID',
    () async {
      final io = MemoryPeers();
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await store.load();
      await store.saveApprovedPair(payload(a), tokenA);
      final obj = jsonDecode(io.raw!) as Map<String, dynamic>;
      final row = (obj['peers'] as List).single as Map<String, dynamic>;
      for (final invalid in [
        {
          ...obj,
          'peers': [row, row],
        },
        {...obj, 'active_node_id': b},
        {
          ...obj,
          'peers': [
            {...row, 'token': tokenA},
          ],
        },
        {
          ...obj,
          'peers': [
            {...row, 'legacy_token_alias': base32(b)},
          ],
        },
        {
          ...obj,
          'pending_forgets': [
            {'node_id': a, 'legacy_token_aliases': []},
          ],
        },
        {
          ...obj,
          'pending_forgets': [
            {
              'node_id': b,
              'legacy_token_aliases': [base32(a)],
            },
          ],
        },
        {...obj, 'version': 1.0},
      ]) {
        expect(
          () => TrustedPeerDirectory.decode(jsonEncode(invalid)),
          throwsFormatException,
        );
      }
      await expectLater(
        store.saveApprovedPair(
          payload(b, addresses: ['127.0.0.1:4433']),
          tokenB,
        ),
        throwsA(isA<TrustedPeerStoreError>()),
      );
      await expectLater(
        store.saveApprovedPair(payload(b, name: tokenB), tokenB),
        throwsA(isA<TrustedPeerStoreError>()),
      );
      expect(io.tokens, {a: tokenA});
    },
  );

  test(
    'changed durable directory detected before writing token, cannot overwrite other records',
    () async {
      final io = MemoryPeers();
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await store.load();
      await store.saveApprovedPair(payload(a), tokenA);
      final separate = TrustedPeerStore(storage: io);
      addTearDown(separate.dispose);
      await separate.load();
      await separate.saveApprovedPair(payload(b), tokenB);
      final committed = io.raw;
      await expectLater(
        store.saveApprovedPair(payload(c), tokenC),
        throwsA(isA<TrustedPeerStoreError>()),
      );
      expect(io.raw, committed);
      expect(io.tokens, {a: tokenA, b: tokenB});
      expect(store.selected, isNull);
    },
  );
  test(
    'migration corrupt readback retains original pair, cannot silently replace corrupt directory',
    () async {
      final io =
          MemoryPeers()
            ..old = legacy(a)
            ..tokens[a] = tokenA
            ..tokens[b] = tokenB
            ..corruptWrite = '{partial';
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await expectLater(store.load(), throwsA(isA<TrustedPeerStoreError>()));
      expect(io.raw, '{partial');
      expect(io.old, legacy(a));
      expect(io.tokens, {a: tokenA, b: tokenB});
      io.corruptWrite = null;
      await expectLater(store.load(), throwsA(isA<TrustedPeerStoreError>()));
      expect(store.selected, isNull);
      expect(io.raw, '{partial');
    },
  );
  test(
    'bounded trusted list rejects seventeenth before Keystore write',
    () async {
      final io = MemoryPeers();
      final store = TrustedPeerStore(storage: io);
      addTearDown(store.dispose);
      await store.load();
      for (var i = 0; i < maxTrustedPeers; i++) {
        final id = i.toRadixString(16).padLeft(64, '0');
        await store.saveApprovedPair(payload(id, name: '电脑 $i'), tokenA);
      }
      final prior = io.raw;
      await expectLater(
        store.saveApprovedPair(payload(c), tokenC),
        throwsA(isA<TrustedPeerStoreError>()),
      );
      expect(io.raw, prior);
      expect(io.tokens.length, maxTrustedPeers);
      expect(io.tokens.containsKey(c), isFalse);
      expect(store.peers.length, maxTrustedPeers);
    },
  );
}
