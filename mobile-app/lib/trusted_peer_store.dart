import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'api_client.dart';
import 'models.dart';
import 'secure_credentials.dart';

const trustedPeersPreference = 'trusted_pcs_v1';
const legacyPeerPreference = 'paired_pc';
const maxTrustedPeers = 16;
const _maxMetadataBytes = 64 * 1024;

/// iroh-base 1.7 Display is lowercase hex. Its parser also accepts unpadded
/// RFC 4648 base32 (case-insensitive). Decode that representation to exactly
/// the same 32 bytes, rejecting non-zero padding bits, so it cannot create a
/// second peer scope or a different Keystore key. This is only syntax/canonical
/// encoding; actual Ed25519 authentication remains in the Rust QUIC handshake.
String canonicalPeerNodeId(String value) {
  if (RegExp(r'^[0-9a-f]{64}$').hasMatch(value)) return value;
  if (!RegExp(r'^[A-Za-z2-7]{52}$').hasMatch(value)) {
    throw const FormatException('电脑身份格式无效');
  }
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567';
  final bytes = <int>[];
  var pending = 0, bits = 0;
  for (final char in value.toUpperCase().split('')) {
    pending = (pending << 5) | alphabet.indexOf(char);
    bits += 5;
    if (bits >= 8) {
      bits -= 8;
      bytes.add(pending >> bits);
      pending &= (1 << bits) - 1;
    }
  }
  if (bytes.length != 32 || bits != 4 || pending != 0)
    throw const FormatException('电脑身份格式无效');
  return bytes.map((value) => value.toRadixString(16).padLeft(2, '0')).join();
}

String _canonicalStoredId(Object? value) {
  if (value is! String || canonicalPeerNodeId(value) != value)
    throw const FormatException('电脑身份格式无效');
  return value;
}

String? _validateAlias(String id, Object? alias) {
  if (alias == null) return null;
  if (alias is! String || alias == id || canonicalPeerNodeId(alias) != id) {
    throw const FormatException('电脑旧凭据标记无效');
  }
  return alias;
}

List<String> _addresses(Object? raw) {
  if (raw is! List || raw.isEmpty || raw.length > 16)
    throw const FormatException('电脑地址列表无效');
  final addresses = <String>{};
  for (final value in raw) {
    if (value is! String || value.length > 80 || value.trim() != value)
      throw const FormatException('电脑地址无效');
    final match = RegExp(
      r'^(?:\[([^\]]+)\]|([0-9.]+)):([1-9][0-9]{0,4})$',
    ).firstMatch(value);
    if (match == null) throw const FormatException('电脑地址无效');
    final host = match.group(1) ?? match.group(2)!;
    final ip = InternetAddress.tryParse(host);
    final port = int.parse(match.group(3)!);
    if (ip == null ||
        port > 65535 ||
        ip.isLoopback ||
        ip.isMulticast ||
        ip.address == '0.0.0.0' ||
        ip.address == '::' ||
        ip.address == '255.255.255.255' ||
        (match.group(1) != null) != (ip.type == InternetAddressType.IPv6)) {
      throw const FormatException('电脑地址无效');
    }
    addresses.add(value);
  }
  return List.unmodifiable(addresses);
}

String _peerName(Object? raw) {
  if (raw is! String ||
      raw.trim().isEmpty ||
      raw.runes.length > 128 ||
      RegExp(r'[\x00-\x1f\x7f\u202a-\u202e\u2066-\u2069]').hasMatch(raw) ||
      raw.contains('/') ||
      raw.contains('\\') ||
      isValidAccessToken(raw.trim()))
    throw const FormatException('电脑名称无效');
  return raw;
}

bool _fields(
  Map<String, dynamic> map,
  Set<String> required,
  Set<String> allowed,
) => required.every(map.containsKey) && map.keys.every(allowed.contains);

/// Only nonsecret, user-visible metadata. Never store a QR invite, granted
/// token, archive URL, relay URL, remote paths or native error in this record.
class TrustedPeerMetadata {
  final String nodeId, displayName;
  final List<String> lanAddrs;
  final String? legacyTokenAlias;

  TrustedPeerMetadata._(
    this.nodeId,
    this.displayName,
    this.lanAddrs,
    this.legacyTokenAlias,
  );

  factory TrustedPeerMetadata.fromApprovedPayload(LanQrPayload payload) {
    if (payload.version != 2) throw const FormatException('旧版配对不能作为可信授权');
    return TrustedPeerMetadata._(
      canonicalPeerNodeId(payload.irohNodeId),
      _peerName(payload.deviceName),
      _addresses(payload.lanAddrs),
      null,
    );
  }

  factory TrustedPeerMetadata._fromJson(Object? raw) {
    if (raw is! Map<String, dynamic> ||
        !_fields(
          raw,
          {'node_id', 'display_name', 'lan_addrs'},
          {'node_id', 'display_name', 'lan_addrs', 'legacy_token_alias'},
        )) {
      throw const FormatException('电脑列表记录无效');
    }
    final id = _canonicalStoredId(raw['node_id']);
    return TrustedPeerMetadata._(
      id,
      _peerName(raw['display_name']),
      _addresses(raw['lan_addrs']),
      _validateAlias(id, raw['legacy_token_alias']),
    );
  }

  factory TrustedPeerMetadata._legacy(String raw) {
    final decoded = _decodeBounded(raw);
    if (decoded is! Map<String, dynamic> ||
        decoded['version'] is! int ||
        decoded['version'] != 2 ||
        !_fields(
          decoded,
          {'version', 'device_name', 'iroh_node_id', 'lan_addrs'},
          {
            'version',
            'device_name',
            'iroh_node_id',
            'lan_addrs',
            'token',
            'server_url',
          },
        ) ||
        decoded['iroh_node_id'] is! String) {
      throw const FormatException('旧配对记录无效或需重新扫码');
    }
    final original = decoded['iroh_node_id'] as String;
    final id = canonicalPeerNodeId(original);
    // Ignore any old token/URL fields. They are never accepted as a grant.
    return TrustedPeerMetadata._(
      id,
      _peerName(decoded['device_name']),
      _addresses(decoded['lan_addrs']),
      original == id ? null : original,
    );
  }

  TrustedPeerMetadata _withAlias(String? alias) => TrustedPeerMetadata._(
    nodeId,
    displayName,
    lanAddrs,
    _validateAlias(nodeId, alias),
  );

  String get shortenedId => nodeId.substring(0, 12);

  Map<String, Object?> toJson() => {
    'node_id': nodeId,
    'display_name': displayName,
    'lan_addrs': lanAddrs,
    if (legacyTokenAlias != null) 'legacy_token_alias': legacyTokenAlias,
  };

  LanQrPayload _pairing(String token) => LanQrPayload(
    version: 2,
    deviceName: displayName,
    irohNodeId: nodeId,
    lanAddrs: lanAddrs,
    token: token,
  );

  @override
  String toString() => 'TrustedPeerMetadata(redacted)';
}

Object? _decodeBounded(String raw) {
  if (raw.length > _maxMetadataBytes ||
      utf8.encode(raw).length > _maxMetadataBytes) {
    throw const FormatException('电脑列表记录过大');
  }
  return jsonDecode(raw);
}

/// A forgotten peer's exact local Keystore key(s). Kept only until deletion
/// and readback confirm. No remote revoke is implied by deleting these keys.
class PendingPeerForget {
  final String nodeId;
  final List<String> legacyTokenAliases;
  PendingPeerForget._(this.nodeId, Iterable<String> aliases)
    : legacyTokenAliases = List.unmodifiable(aliases) {
    if (legacyTokenAliases.length > 2 ||
        legacyTokenAliases.toSet().length != legacyTokenAliases.length ||
        legacyTokenAliases.any(
          (alias) => _validateAlias(nodeId, alias) == null,
        )) {
      throw const FormatException('电脑清理记录无效');
    }
  }
  Iterable<String> get tokenKeys sync* {
    yield nodeId;
    yield* legacyTokenAliases;
  }

  factory PendingPeerForget._fromJson(Object? raw) {
    if (raw is! Map<String, dynamic> ||
        !_fields(
          raw,
          {'node_id', 'legacy_token_aliases'},
          {'node_id', 'legacy_token_aliases'},
        ) ||
        raw['legacy_token_aliases'] is! List ||
        (raw['legacy_token_aliases'] as List).any(
          (value) => value is! String,
        )) {
      throw const FormatException('电脑清理记录无效');
    }
    return PendingPeerForget._(
      _canonicalStoredId(raw['node_id']),
      List<String>.from(raw['legacy_token_aliases']),
    );
  }
  Map<String, Object?> _json() => {
    'node_id': nodeId,
    'legacy_token_aliases': legacyTokenAliases,
  };
  @override
  String toString() => 'PendingPeerForget(redacted)';
}

class TrustedPeerDirectory {
  final Map<String, TrustedPeerMetadata> peers;
  final String? activeNodeId;
  final Map<String, PendingPeerForget> pendingForgets;

  TrustedPeerDirectory._(
    Map<String, TrustedPeerMetadata> peers,
    this.activeNodeId,
    Map<String, PendingPeerForget> pending,
  ) : peers = Map.unmodifiable(peers),
      pendingForgets = Map.unmodifiable(pending) {
    if (peers.length + pending.length > maxTrustedPeers ||
        activeNodeId != null && !peers.containsKey(activeNodeId) ||
        peers.keys.any(pending.containsKey))
      throw const FormatException('电脑列表选择状态无效');
  }
  factory TrustedPeerDirectory.empty() => TrustedPeerDirectory._({}, null, {});

  factory TrustedPeerDirectory.decode(String raw) {
    final decoded = _decodeBounded(raw);
    if (decoded is! Map<String, dynamic> ||
        decoded['version'] is! int ||
        decoded['version'] != 1 ||
        !_fields(
          decoded,
          {'version', 'active_node_id', 'peers', 'pending_forgets'},
          {'version', 'active_node_id', 'peers', 'pending_forgets'},
        ) ||
        decoded['peers'] is! List ||
        decoded['pending_forgets'] is! List) {
      throw const FormatException('电脑列表记录无效');
    }
    final rows = decoded['peers'] as List,
        pendingRows = decoded['pending_forgets'] as List;
    if (rows.length + pendingRows.length > maxTrustedPeers)
      throw const FormatException('电脑列表记录过多');
    final peers = <String, TrustedPeerMetadata>{};
    final pending = <String, PendingPeerForget>{};
    for (final raw in rows) {
      final peer = TrustedPeerMetadata._fromJson(raw);
      if (peers.containsKey(peer.nodeId)) throw const FormatException('电脑身份重复');
      peers[peer.nodeId] = peer;
    }
    for (final raw in pendingRows) {
      final entry = PendingPeerForget._fromJson(raw);
      if (pending.containsKey(entry.nodeId))
        throw const FormatException('电脑清理记录重复');
      pending[entry.nodeId] = entry;
    }
    final id = decoded['active_node_id'];
    return TrustedPeerDirectory._(
      peers,
      id == null ? null : _canonicalStoredId(id),
      pending,
    );
  }

  List<TrustedPeerMetadata> get orderedPeers =>
      peers.values.toList()..sort((a, b) {
        final display = a.displayName.toLowerCase().compareTo(
          b.displayName.toLowerCase(),
        );
        return display != 0 ? display : a.nodeId.compareTo(b.nodeId);
      });

  String encode() {
    final ids = peers.keys.toList()..sort(),
        deletes = pendingForgets.keys.toList()..sort();
    return jsonEncode({
      'version': 1,
      'active_node_id': activeNodeId,
      'peers': [for (final id in ids) peers[id]!.toJson()],
      'pending_forgets': [
        for (final id in deletes) pendingForgets[id]!._json(),
      ],
    });
  }
}

abstract interface class TrustedPeerPersistence {
  Future<String?> readDirectory();
  Future<void> writeDirectory(String value);
  Future<String?> readLegacy();
  Future<void> removeLegacy();
  Future<String?> readToken(String keyNodeId);
  Future<void> writeToken(String keyNodeId, String token);
  Future<void> deleteToken(String keyNodeId);
}

class PreferencesTrustedPeerPersistence implements TrustedPeerPersistence {
  final Future<SharedPreferences> Function() preferences;
  PreferencesTrustedPeerPersistence({
    Future<SharedPreferences> Function()? preferences,
  }) : preferences = preferences ?? SharedPreferences.getInstance;

  Future<String?> _read(String key) async {
    final prefs = await preferences();
    await prefs.reload(); // Read back from the platform, not just write cache.
    final raw = prefs.get(key);
    if (raw == null || raw is String) return raw as String?;
    throw const FormatException('电脑列表存储格式无效');
  }

  @override
  Future<String?> readDirectory() => _read(trustedPeersPreference);
  @override
  Future<String?> readLegacy() => _read(legacyPeerPreference);
  @override
  Future<void> writeDirectory(String value) async {
    if (!await (await preferences()).setString(trustedPeersPreference, value))
      throw const TrustedPeerStoreError();
  }

  @override
  Future<void> removeLegacy() async {
    if (!await (await preferences()).remove(legacyPeerPreference))
      throw const TrustedPeerStoreError();
  }

  @override
  Future<String?> readToken(String keyNodeId) =>
      SecureCredentials.readPeerToken(keyNodeId);
  @override
  Future<void> writeToken(String keyNodeId, String token) =>
      SecureCredentials.writePeerToken(keyNodeId, token);
  @override
  Future<void> deleteToken(String keyNodeId) =>
      SecureCredentials.deletePeerToken(keyNodeId);
}

class TrustedPeerStoreError implements Exception {
  final String message;
  const TrustedPeerStoreError([this.message = '电脑配对存储未能安全确认，请重试']);
  @override
  String toString() => message;
}

enum LegacyPeerStatus {
  none,

  /// Old data is retained and cannot be used as an alternative selected peer.
  preservedInvalid,
  preservedUnavailable,
  preservedConflict,
  cleanupPending,
  migrated,
}

enum ForgetPeerResult { forgottenLocally, localCleanupPending }

/// Process-only capability snapshot. Must not be persisted, logged or used
/// after selection or credential generation changes. Actual Rust I/O still
/// authenticates exact node ID and granted token.
class SelectedPeerSnapshot {
  final Object _owner;
  final int selectionGeneration, credentialGeneration;
  final TrustedPeerMetadata metadata;
  final String _token;
  const SelectedPeerSnapshot._(
    this._owner,
    this.selectionGeneration,
    this.credentialGeneration,
    this.metadata,
    this._token,
  );
  String get nodeId => metadata.nodeId;
  LanQrPayload get pairing => metadata._pairing(_token);
  @override
  String toString() => 'SelectedPeerSnapshot(redacted)';
}

class TrustedPeerSummary {
  final TrustedPeerMetadata metadata;
  final bool credentialAvailable;
  const TrustedPeerSummary(this.metadata, this.credentialAvailable);
}

/// Single serialized store per Home lifecycle. All list/switch/approved-pair/
/// forget operations are explicit. No network calls or implicit pairing, no
/// automatic selection of another peer if the active one is missing/forgotten.
class TrustedPeerStore extends ChangeNotifier {
  final TrustedPeerPersistence _storage;
  final Object _owner = Object();
  Future<void> _tail = Future.value();
  TrustedPeerDirectory _directory = TrustedPeerDirectory.empty();
  final _tokens = <String, String>{};
  final _credentialEpochs = <String, int>{};
  int _nextCredentialEpoch = 0, _selectionEpoch = 0, _operations = 0;
  bool _loaded = false, _disposed = false;
  String? _durableDirectoryRaw;
  LegacyPeerStatus _legacyStatus = LegacyPeerStatus.none;

  TrustedPeerStore({TrustedPeerPersistence? storage})
    : _storage = storage ?? PreferencesTrustedPeerPersistence();

  bool get ready => _loaded && !_disposed;
  bool get busy => _operations > 0;
  TrustedPeerDirectory get directory => _directory;
  LegacyPeerStatus get legacyStatus => _legacyStatus;
  List<TrustedPeerSummary> get peers => List.unmodifiable(
    _directory.orderedPeers.map(
      (p) => TrustedPeerSummary(p, _tokens.containsKey(p.nodeId)),
    ),
  );

  SelectedPeerSnapshot? get selected {
    if (!ready || busy) return null;
    final id = _directory.activeNodeId;
    final peer = _directory.peers[id],
        token = _tokens[id],
        epoch = _credentialEpochs[id];
    if (peer == null || token == null || epoch == null) return null;
    return SelectedPeerSnapshot._(_owner, _selectionEpoch, epoch, peer, token);
  }

  bool isCurrent(SelectedPeerSnapshot snapshot) =>
      ready &&
      !busy &&
      identical(snapshot._owner, _owner) &&
      snapshot.selectionGeneration == _selectionEpoch &&
      snapshot.nodeId == _directory.activeNodeId &&
      isCredentialCurrent(snapshot);
  bool isCredentialCurrent(SelectedPeerSnapshot snapshot) =>
      ready &&
      identical(snapshot._owner, _owner) &&
      _directory.peers.containsKey(snapshot.nodeId) &&
      _credentialEpochs[snapshot.nodeId] == snapshot.credentialGeneration &&
      _tokens[snapshot.nodeId] == snapshot._token;
  bool hasCredentialEpoch(String id, int epoch) =>
      ready &&
      _directory.peers.containsKey(id) &&
      _credentialEpochs[id] == epoch &&
      _tokens.containsKey(id);

  void _notify() {
    if (!_disposed) notifyListeners();
  }

  Future<T> _operation<T>(Future<T> Function() work) {
    if (_disposed) return Future.error(const TrustedPeerStoreError());
    // Invalidate outstanding selected-source callbacks immediately, before
    // asynchronous prefs/Keystore writes; even A->B->A cannot revive them.
    _selectionEpoch++;
    _operations++;
    _notify();
    final result = _tail.then((_) async {
      try {
        return await work();
      } on TrustedPeerStoreError {
        rethrow;
      } catch (_) {
        throw const TrustedPeerStoreError();
      } finally {
        _operations--;
        _notify();
      }
    });
    _tail = result.then<void>((_) {}, onError: (Object _, StackTrace __) {});
    return result;
  }

  Future<String?> _validToken(String key) async {
    final token = await _storage.readToken(key);
    return token != null && isValidAccessToken(token) ? token : null;
  }

  Future<String?> _tryToken(String key) async {
    try {
      return await _validToken(key);
    } catch (_) {
      return null;
    }
  }

  void _setDirectory(
    TrustedPeerDirectory value,
    Map<String, String> tokens, {
    String? renewedNode,
  }) {
    final ids = <String>{..._credentialEpochs.keys, ...value.peers.keys};
    for (final id in ids) {
      if (!value.peers.containsKey(id)) {
        _credentialEpochs.remove(id);
        continue;
      }
      if (!_credentialEpochs.containsKey(id) ||
          _tokens[id] != tokens[id] ||
          id == renewedNode) {
        _credentialEpochs[id] = ++_nextCredentialEpoch;
      }
    }
    _directory = value;
    _tokens
      ..clear()
      ..addAll(tokens);
    _loaded = true;
  }

  Future<void> _writeDirectory(TrustedPeerDirectory value) async {
    final encoded = value.encode();
    if (await _storage.readDirectory() != _durableDirectoryRaw)
      throw const TrustedPeerStoreError('电脑列表已变化，请重新读取');
    // Some platform preference APIs can update their cache even on failure.
    // Treat durable exact read-back as the only authoritative confirmation.
    try {
      await _storage.writeDirectory(encoded);
    } catch (_) {
      /* verify actual state */
    }
    final readback = await _storage.readDirectory();
    if (readback != encoded) throw const TrustedPeerStoreError();
    TrustedPeerDirectory.decode(readback!);
    _durableDirectoryRaw = readback;
  }

  Future<void> _writeToken(String id, String token) async {
    await _storage.writeToken(id, token);
    if (await _storage.readToken(id) != token)
      throw const TrustedPeerStoreError('电脑授权未能安全保存');
  }

  Future<LegacyPeerStatus> _finishLegacy(
    TrustedPeerMetadata old,
    String raw,
    TrustedPeerDirectory value,
    Map<String, String> tokens,
  ) async {
    final peer = value.peers[old.nodeId];
    final token = tokens[old.nodeId];
    if (peer == null)
      return LegacyPeerStatus
          .preservedConflict; // never resurrect a forgotten peer
    if (token == null) return LegacyPeerStatus.preservedUnavailable;
    // Only a matching exact identity and a verified canonical token can
    // retire legacy metadata. An old alias holding a different grant remains.
    if (old.legacyTokenAlias != null) {
      if (peer.legacyTokenAlias != old.legacyTokenAlias)
        return LegacyPeerStatus.preservedConflict;
      final aliasToken = await _storage.readToken(old.legacyTokenAlias!);
      if (aliasToken != null && aliasToken != token)
        return LegacyPeerStatus.preservedConflict;
    }
    if (await _storage.readDirectory() != _durableDirectoryRaw) {
      throw const TrustedPeerStoreError('电脑列表已变化，请重新读取');
    }
    if (await _tryToken(old.nodeId) != token) {
      _setDirectory(value, {..._tokens}..remove(old.nodeId));
      return LegacyPeerStatus.preservedUnavailable;
    }
    if (await _storage.readLegacy() != raw)
      return LegacyPeerStatus.cleanupPending;
    try {
      await _storage.removeLegacy();
      if (await _storage.readLegacy() != null)
        return LegacyPeerStatus.cleanupPending;
      if (old.legacyTokenAlias != null &&
          await _storage.readToken(old.legacyTokenAlias!) == token) {
        // Same canonical identity only, never another peer's key.
        await _storage.deleteToken(old.legacyTokenAlias!);
        if (await _storage.readToken(old.legacyTokenAlias!) != null)
          return LegacyPeerStatus.cleanupPending;
      }
      return LegacyPeerStatus.migrated;
    } catch (_) {
      return LegacyPeerStatus.cleanupPending;
    }
  }

  Future<void> _load() async {
    // A corrupt new directory is authoritative-but-unusable. Do not overwrite
    // it or silently fall back to obsolete paired_pc, which could have been
    // explicitly forgotten. Recover by explicit repair/re-pair, not guessing.
    final raw = await _storage.readDirectory();
    final directory = raw == null ? null : TrustedPeerDirectory.decode(raw);
    _durableDirectoryRaw = raw;
    String? legacyRaw;
    TrustedPeerMetadata? legacy;
    _legacyStatus = LegacyPeerStatus.none;
    try {
      legacyRaw = await _storage.readLegacy();
    } catch (_) {
      _legacyStatus = LegacyPeerStatus.preservedInvalid;
    }
    if (legacyRaw != null) {
      try {
        legacy = TrustedPeerMetadata._legacy(legacyRaw);
      } catch (_) {
        _legacyStatus = LegacyPeerStatus.preservedInvalid;
      }
    }
    if (directory != null) {
      final tokens = <String, String>{};
      for (final id in directory.peers.keys) {
        final token = await _tryToken(id);
        if (token != null) tokens[id] = token;
      }
      // Resume an interrupted alias migration only when the new durable
      // directory explicitly carries that exact old alias and same NodeId,
      // and the canonical Keystore slot is truly empty (not unreadable).
      if (legacy != null &&
          legacy.legacyTokenAlias != null &&
          directory.peers[legacy.nodeId]?.legacyTokenAlias ==
              legacy.legacyTokenAlias &&
          !tokens.containsKey(legacy.nodeId)) {
        try {
          final canonical = await _storage.readToken(legacy.nodeId);
          final alias = await _validToken(legacy.legacyTokenAlias!);
          if (canonical == null &&
              alias != null &&
              !legacy.displayName.contains(alias)) {
            await _writeToken(legacy.nodeId, alias);
            tokens[legacy.nodeId] = alias;
          }
        } catch (_) {
          /* preserve legacy, no network fallback */
        }
      }
      if (await _storage.readDirectory() != _durableDirectoryRaw) {
        throw const TrustedPeerStoreError('电脑列表已变化，请重新读取');
      }
      _setDirectory(directory, tokens);
      if (legacy != null && legacyRaw != null) {
        try {
          _legacyStatus = await _finishLegacy(
            legacy,
            legacyRaw,
            directory,
            tokens,
          );
        } on TrustedPeerStoreError {
          rethrow;
        } catch (_) {
          _legacyStatus = LegacyPeerStatus.cleanupPending;
        }
      }
      return;
    }
    if (legacy == null) {
      _setDirectory(TrustedPeerDirectory.empty(), {});
      return;
    }
    // Legacy v2 only. Never trust a plaintext token/QR invite in preferences.
    final originalKey = legacy.legacyTokenAlias ?? legacy.nodeId;
    final token = await _tryToken(originalKey);
    if (token == null || legacy.displayName.contains(token)) {
      _legacyStatus = LegacyPeerStatus.preservedUnavailable;
      _setDirectory(TrustedPeerDirectory.empty(), {});
      return;
    }
    if (originalKey != legacy.nodeId) {
      final canonical = await _storage.readToken(legacy.nodeId);
      if (canonical != null && canonical != token) {
        _legacyStatus = LegacyPeerStatus.preservedConflict;
        _setDirectory(TrustedPeerDirectory.empty(), {});
        return;
      }
      if (canonical == null) await _writeToken(legacy.nodeId, token);
    }
    final migrated = TrustedPeerDirectory._(
      {legacy.nodeId: legacy},
      legacy.nodeId,
      {},
    );
    await _writeDirectory(migrated);
    if (await _storage.readToken(legacy.nodeId) != token)
      throw const TrustedPeerStoreError();
    _setDirectory(migrated, {legacy.nodeId: token});
    try {
      _legacyStatus = await _finishLegacy(
        legacy,
        legacyRaw!,
        migrated,
        _tokens,
      );
    } on TrustedPeerStoreError {
      rethrow;
    } catch (_) {
      _legacyStatus = LegacyPeerStatus.cleanupPending;
    }
  }

  Future<void> load() => _operation(() async {
    try {
      await _load();
    } catch (_) {
      // No cached access after an unreadable/corrupt store; keep disk intact.
      _loaded = false;
      _directory = TrustedPeerDirectory.empty();
      _tokens.clear();
      _credentialEpochs.clear();
      throw const TrustedPeerStoreError('电脑配对记录未能确认，已停止访问；原记录未删除');
    }
  });

  void _requireReady() {
    if (!ready) throw const TrustedPeerStoreError('请先读取电脑配对记录');
  }

  /// Input must be from the verified approved claim response, never the QR
  /// invitation. UI is responsible for matching pending request + phone ID.
  Future<void> saveApprovedPair(LanQrPayload payload, String grantedToken) =>
      _operation(() async {
        _requireReady();
        if (!isValidAccessToken(grantedToken))
          throw const TrustedPeerStoreError('电脑授权无效');
        final incoming = TrustedPeerMetadata.fromApprovedPayload(payload);
        if (incoming.displayName.contains(grantedToken) ||
            (payload.token.isNotEmpty &&
                isValidAccessToken(payload.token) &&
                incoming.displayName.contains(payload.token))) {
          throw const TrustedPeerStoreError('电脑名称不能包含授权凭据');
        }
        final id = incoming.nodeId;
        if (_directory.pendingForgets.containsKey(id))
          throw const TrustedPeerStoreError('该电脑的本地凭据待清理，请先完成清理');
        if (!_directory.peers.containsKey(id) &&
            _directory.peers.length + _directory.pendingForgets.length >=
                maxTrustedPeers) {
          throw const TrustedPeerStoreError('可信电脑数量已达上限，请先解除不再使用的电脑');
        }
        final previous = _directory.peers[id];
        final peer = incoming._withAlias(previous?.legacyTokenAlias);
        final before = await _storage.readDirectory();
        if (before != _durableDirectoryRaw) {
          _loaded = false;
          _tokens.clear();
          _credentialEpochs.clear();
          throw const TrustedPeerStoreError('电脑列表已变化，请重新读取');
        }
        final oldToken = await _storage.readToken(id);
        final updated = TrustedPeerDirectory._(
          {..._directory.peers, id: peer},
          id,
          _directory.pendingForgets,
        );
        try {
          await _writeToken(id, grantedToken);
          await _writeDirectory(updated);
          if (await _storage.readToken(id) != grantedToken)
            throw const TrustedPeerStoreError();
        } catch (_) {
          // Compensate only if old metadata is provably still durable and the
          // token is exactly what this operation wrote. On ambiguous commit,
          // leave credentials intact, block access and require reload.
          try {
            if (await _storage.readDirectory() == before &&
                await _storage.readToken(id) == grantedToken) {
              if (oldToken == null)
                await _storage.deleteToken(id);
              else if (isValidAccessToken(oldToken))
                await _writeToken(id, oldToken);
            }
          } catch (_) {
            /* fail closed below */
          }
          _loaded = false;
          _tokens.clear();
          _credentialEpochs.clear();
          throw const TrustedPeerStoreError('电脑授权保存未确认，请重新读取；其他电脑凭据未修改');
        }
        _setDirectory(updated, {..._tokens, id: grantedToken}, renewedNode: id);
      });

  Future<void> select(String selectedNodeId) => _operation(() async {
    _requireReady();
    final id = canonicalPeerNodeId(selectedNodeId);
    if (!_directory.peers.containsKey(id))
      throw const TrustedPeerStoreError('该电脑未配对');
    final token = await _tryToken(id);
    final updated = TrustedPeerDirectory._(
      _directory.peers,
      id,
      _directory.pendingForgets,
    );
    try {
      await _writeDirectory(updated);
    } catch (_) {
      _loaded = false;
      _directory = TrustedPeerDirectory.empty();
      _tokens.clear();
      _credentialEpochs.clear();
      throw const TrustedPeerStoreError('电脑选择未能安全保存，请重新读取');
    }
    final tokens = {..._tokens};
    final confirmed = await _tryToken(id);
    if (token == null || confirmed != token)
      tokens.remove(id);
    else
      tokens[id] = token;
    _setDirectory(updated, tokens);
  });

  Future<ForgetPeerResult> _finishForget(PendingPeerForget entry) async {
    // All keys belong to this exact canonical NodeId. No enumeration or
    // clearing other secure-storage keys. Metadata tombstone remains on any
    // failure, and is never considered a candidate pairing.
    try {
      if (await _storage.readDirectory() != _durableDirectoryRaw ||
          _directory.peers.containsKey(entry.nodeId) ||
          !identical(_directory.pendingForgets[entry.nodeId], entry)) {
        _loaded = false;
        _tokens.clear();
        _credentialEpochs.clear();
        return ForgetPeerResult.localCleanupPending;
      }
      for (final key in entry.tokenKeys) {
        await _storage.deleteToken(key);
        if (await _storage.readToken(key) != null)
          return ForgetPeerResult.localCleanupPending;
      }
      final legacy = await _storage.readLegacy();
      if (legacy != null) {
        TrustedPeerMetadata? old;
        try {
          old = TrustedPeerMetadata._legacy(legacy);
        } catch (_) {}
        if (old?.nodeId == entry.nodeId) {
          await _storage.removeLegacy();
          if (await _storage.readLegacy() != null)
            return ForgetPeerResult.localCleanupPending;
        }
      }
      final pending = {..._directory.pendingForgets}..remove(entry.nodeId);
      final updated = TrustedPeerDirectory._(
        _directory.peers,
        _directory.activeNodeId,
        pending,
      );
      await _writeDirectory(updated);
      _setDirectory(updated, {..._tokens});
      return ForgetPeerResult.forgottenLocally;
    } catch (_) {
      return ForgetPeerResult.localCleanupPending;
    }
  }

  /// Exact confirmed target only. The PC-side permission still exists until
  /// revoked on that computer. Forgetting active never auto-selects another.
  Future<ForgetPeerResult> forget(String targetNodeId) => _operation(() async {
    _requireReady();
    final id = canonicalPeerNodeId(targetNodeId);
    final peer = _directory.peers[id];
    if (peer == null) throw const TrustedPeerStoreError('该电脑未配对');
    final peers = {..._directory.peers}..remove(id);
    final aliases = <String>{
      if (peer.legacyTokenAlias != null) peer.legacyTokenAlias!,
    };
    final legacyRaw = await _storage.readLegacy();
    if (legacyRaw != null) {
      TrustedPeerMetadata? old;
      try {
        old = TrustedPeerMetadata._legacy(legacyRaw);
      } catch (_) {}
      if (old?.nodeId == id && old?.legacyTokenAlias != null)
        aliases.add(old!.legacyTokenAlias!);
    }
    final pending = PendingPeerForget._(id, aliases);
    final updated = TrustedPeerDirectory._(
      peers,
      _directory.activeNodeId == id ? null : _directory.activeNodeId,
      {..._directory.pendingForgets, id: pending},
    );
    try {
      await _writeDirectory(updated);
    } catch (_) {
      _loaded = false;
      _directory = TrustedPeerDirectory.empty();
      _tokens.clear();
      _credentialEpochs.clear();
      throw const TrustedPeerStoreError('解除配对未能确认，未删除凭据，请重新读取');
    }
    _setDirectory(updated, {..._tokens}..remove(id));
    return _finishForget(pending);
  });

  /// Explicit retry after interrupted local deletion. No remote calls. Do not
  /// automatically delete keys from an externally corrupted preference.
  Future<ForgetPeerResult> retryForgetCleanup(String targetNodeId) =>
      _operation(() async {
        _requireReady();
        final entry =
            _directory.pendingForgets[canonicalPeerNodeId(targetNodeId)];
        if (entry == null) throw const TrustedPeerStoreError('没有待清理的电脑凭据');
        return _finishForget(entry);
      });

  @override
  void dispose() {
    _disposed = true;
    _tokens.clear();
    _credentialEpochs.clear();
    super.dispose();
  }
}
