import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'download_service.dart';

enum HistoryRoute {
  lanCandidate('局域网地址候选'),
  wanCandidate('跨网 P2P 候选'),
  archive('服务器存档');

  final String label;
  const HistoryRoute(this.label);
}

enum HistoryPath {
  direct('直接 P2P'),
  relay('自建中继 P2P'),
  mixed('P2P（直连与中继切换）'),
  unknown('P2P（实际路径未确认）'),
  archive('服务器存档');

  final String label;
  const HistoryPath(this.label);
}

/// Persist only a verified completion. Candidate and observed paths differ:
/// a LAN candidate might actually reach the peer through a private relay.
/// "New" means useful file bytes in this successful attempt, not cumulative
/// socket bytes or retransmissions. No rate is inferred for unknown resume
/// offsets or a zero-millisecond timer.
class TransferHistoryRecord {
  final DateTime completedAt;
  final HistoryRoute route;
  final HistoryPath path;
  final int verifiedBytes, elapsedMs;
  final int? resumedBytes;

  TransferHistoryRecord({
    required DateTime completedAt,
    required this.route,
    required this.path,
    required this.verifiedBytes,
    required this.resumedBytes,
    required this.elapsedMs,
  }) : completedAt = _minute(completedAt) {
    if (verifiedBytes < 0 ||
        verifiedBytes > 10 * 1024 * 1024 * 1024 ||
        resumedBytes != null &&
            (resumedBytes! < 0 || resumedBytes! > verifiedBytes) ||
        elapsedMs < 0 ||
        elapsedMs > const Duration(days: 7).inMilliseconds ||
        (route == HistoryRoute.archive) != (path == HistoryPath.archive)) {
      throw const FormatException('invalid transfer statistics');
    }
  }

  static DateTime _minute(DateTime value) =>
      DateTime.fromMillisecondsSinceEpoch(
        value.millisecondsSinceEpoch ~/ 60000 * 60000,
        isUtc: true,
      );

  factory TransferHistoryRecord.fromVerifiedReceipt(
    DownloadReceipt receipt, {
    required int attemptElapsedMs,
    int? archiveResumedBytes,
    DateTime? completedAt,
  }) {
    // This is a verified-download receipt, never a progress snapshot.
    if (!RegExp(r'^[0-9a-f]{64}$').hasMatch(receipt.sha256Hex)) {
      throw const FormatException('missing verified transfer receipt');
    }
    final route = switch (receipt.route) {
      'LanDirect' => HistoryRoute.lanCandidate,
      'WanP2p' => HistoryRoute.wanCandidate,
      'ServerArchive' => HistoryRoute.archive,
      _ => throw const FormatException('unknown route'),
    };
    final p2p = receipt.p2p;
    if (route == HistoryRoute.archive && p2p != null ||
        p2p != null &&
            (p2p.sizeBytes != receipt.sizeBytes ||
                p2p.sha256 != receipt.sha256Hex)) {
      throw const FormatException('inconsistent transfer receipt');
    }
    final observation = p2p?.transport;
    final path =
        route == HistoryRoute.archive
            ? HistoryPath.archive
            : observation?.observedDirect == true &&
                observation?.observedRelay == true
            ? HistoryPath.mixed
            : observation?.observedDirect == true
            ? HistoryPath.direct
            : observation?.observedRelay == true
            ? HistoryPath.relay
            : HistoryPath.unknown;
    return TransferHistoryRecord(
      completedAt: completedAt ?? DateTime.now(),
      route: route,
      path: path,
      verifiedBytes: receipt.sizeBytes,
      resumedBytes:
          route == HistoryRoute.archive
              ? archiveResumedBytes
              : p2p?.resumedBytes,
      elapsedMs: attemptElapsedMs,
    );
  }

  int? get newlyReceivedBytes =>
      resumedBytes == null ? null : verifiedBytes - resumedBytes!;
  double? get effectiveBytesPerSecond =>
      elapsedMs <= 0 || newlyReceivedBytes == null
          ? null
          : newlyReceivedBytes! * 1000 / elapsedMs;

  // This allowlist is the complete durable schema. No names, paths, IDs,
  // endpoint addresses, hashes, raw error strings, or exact-second times.
  Map<String, Object?> toJson() => {
    'at': completedAt.millisecondsSinceEpoch,
    'route': route.name,
    'path': path.name,
    'size': verifiedBytes,
    'resume': resumedBytes,
    'elapsed': elapsedMs,
  };

  factory TransferHistoryRecord.fromJson(Object? raw) {
    if (raw is! Map<String, dynamic> ||
        raw.length != 6 ||
        !const {
          'at',
          'route',
          'path',
          'size',
          'resume',
          'elapsed',
        }.every(raw.containsKey) ||
        raw['at'] is! int ||
        raw['route'] is! String ||
        raw['path'] is! String ||
        raw['size'] is! int ||
        raw['elapsed'] is! int ||
        raw['resume'] != null && raw['resume'] is! int) {
      throw const FormatException('invalid history record');
    }
    final at = raw['at'] as int;
    if (at < 0 || at > 8640000000000000 || at % 60000 != 0) {
      throw const FormatException('invalid history timestamp');
    }
    return TransferHistoryRecord(
      completedAt: DateTime.fromMillisecondsSinceEpoch(at, isUtc: true),
      route: HistoryRoute.values.byName(raw['route']),
      path: HistoryPath.values.byName(raw['path']),
      verifiedBytes: raw['size'],
      resumedBytes: raw['resume'],
      elapsedMs: raw['elapsed'],
    );
  }
}

/// Display name lives only in process memory. Restored rows are deliberately
/// generic and cannot be retried/opened by a persisted path.
class TransferHistoryEntry {
  final TransferHistoryRecord record;
  final String? sessionTitle;
  const TransferHistoryEntry(this.record, {this.sessionTitle});
}

const transferHistoryKey = 'redacted_transfer_history_v1';
const maxTransferHistoryEntries = 20;
const transferHistoryTtl = Duration(days: 7);
const _maxStoredChars = 16 * 1024;

abstract interface class TransferHistoryStorage {
  Future<String?> read();
  Future<void> write(String value);
  Future<void> clear();
}

/// Uses the application's existing local preferences, with a dedicated key;
/// clearing history cannot touch credentials, downloads or configuration.
class PreferencesTransferHistoryStorage implements TransferHistoryStorage {
  final Future<SharedPreferences> Function() preferences;
  PreferencesTransferHistoryStorage({
    Future<SharedPreferences> Function()? preferences,
  }) : preferences = preferences ?? SharedPreferences.getInstance;
  @override
  Future<String?> read() async {
    final prefs = await preferences();
    final value = prefs.get(transferHistoryKey);
    if (value == null || value is String) return value as String?;
    // Remove only our key if a damaged/old preference has the wrong type.
    if (!await prefs.remove(transferHistoryKey)) {
      throw const TransferHistoryStorageError();
    }
    return null;
  }

  @override
  Future<void> write(String value) async {
    if (!await (await preferences()).setString(transferHistoryKey, value)) {
      throw const TransferHistoryStorageError();
    }
  }

  @override
  Future<void> clear() async {
    if (!await (await preferences()).remove(transferHistoryKey)) {
      throw const TransferHistoryStorageError();
    }
  }
}

class TransferHistoryStorageError implements Exception {
  const TransferHistoryStorageError();
}

/// Opaque process-local ticket. Clear invalidates tickets from jobs already
/// in flight: their eventual completions cannot resurrect a cleared list.
class TransferHistoryTicket {
  final Object _owner;
  final int _epoch;
  const TransferHistoryTicket._(this._owner, this._epoch);
}

/// One instance per Home lifecycle, all durable operations serialized.
/// No persistent filename or transfer key is accepted by the storage API.
class TransferHistoryStore extends ChangeNotifier {
  final TransferHistoryStorage _storage;
  final DateTime Function() _now;
  final Object _owner = Object();
  Future<void> _tail = Future.value();
  List<TransferHistoryEntry> _entries = const [];
  int _epoch = 0;
  bool _loaded = false, _disposed = false;

  TransferHistoryStore({
    TransferHistoryStorage? storage,
    DateTime Function()? now,
  }) : _storage = storage ?? PreferencesTransferHistoryStorage(),
       _now = now ?? DateTime.now;

  List<TransferHistoryEntry> get entries => List.unmodifiable(_prune(_entries));
  TransferHistoryTicket begin() => TransferHistoryTicket._(_owner, _epoch);
  bool _eligible(TransferHistoryTicket ticket) =>
      identical(ticket._owner, _owner) && ticket._epoch == _epoch && !_disposed;

  Future<T> _serial<T>(Future<T> Function() work) {
    final operation = _tail.then((_) => work());
    _tail = operation.then<void>((_) {}, onError: (Object _, StackTrace __) {});
    // Caller observes failures, without poisoning subsequent operations.
    return operation;
  }

  List<TransferHistoryEntry> _prune(Iterable<TransferHistoryEntry> entries) {
    final now = _now().toUtc();
    final cutoff = now.subtract(transferHistoryTtl);
    return entries
        .where(
          (entry) =>
              !entry.record.completedAt.isAfter(now) &&
              entry.record.completedAt.isAfter(cutoff),
        )
        .take(maxTransferHistoryEntries)
        .toList();
  }

  String _encode(Iterable<TransferHistoryEntry> entries) => jsonEncode({
    'version': 1,
    'records': entries.map((entry) => entry.record.toJson()).toList(),
  });
  Future<void> _persist(List<TransferHistoryEntry> entries) async {
    if (entries.isEmpty) {
      await _storage.clear();
    } else {
      await _storage.write(_encode(entries));
    }
  }

  void _publish(List<TransferHistoryEntry> entries) {
    _entries = List.unmodifiable(entries);
    if (!_disposed) notifyListeners();
  }

  Future<void> _load() async {
    if (_loaded) return;
    final raw = await _storage.read();
    final restored = <TransferHistoryEntry>[];
    if (raw != null && raw.length <= _maxStoredChars) {
      try {
        final decoded = jsonDecode(raw);
        if (decoded is Map<String, dynamic> &&
            decoded.length == 2 &&
            decoded['version'] == 1 &&
            decoded['records'] is List &&
            (decoded['records'] as List).length <= maxTransferHistoryEntries) {
          for (final item in decoded['records'] as List) {
            try {
              restored.add(
                TransferHistoryEntry(TransferHistoryRecord.fromJson(item)),
              );
            } catch (_) {
              /* Reject malformed or unexpected fields; never retain raw data. */
            }
          }
        }
      } catch (_) {
        /* Malformed/legacy data is cleared below. */
      }
    }
    final pruned = _prune(restored);
    if (raw != null && (pruned.isEmpty || raw != _encode(pruned))) {
      await _persist(pruned);
    }
    _loaded = true;
    _publish(pruned);
  }

  /// Call at startup and resume, even if no new transfers complete.
  Future<void> load() => _serial(() async {
    await _load();
    final valid = _prune(_entries);
    if (valid.length != _entries.length) {
      await _persist(valid);
      _publish(valid);
    }
  });

  /// Returns false if a clear/dispose invalidated this transfer ticket.
  /// History failure never affects the success of the verified download.
  Future<bool> add(
    TransferHistoryTicket ticket,
    TransferHistoryRecord record, {
    String? sessionTitle,
  }) => _serial(() async {
    if (!_eligible(ticket)) return false;
    await _load();
    if (!_eligible(ticket)) return false;
    final cleanTitle = sessionTitle?.replaceAll(
      RegExp(r'[\x00-\x1f\x7f]'),
      ' ',
    );
    final displayTitle =
        cleanTitle == null || cleanTitle.isEmpty
            ? null
            : String.fromCharCodes(cleanTitle.runes.take(160));
    final updated = _prune([
      TransferHistoryEntry(record, sessionTitle: displayTitle),
      ..._entries,
    ]);
    await _persist(updated);
    // A clear queued during the write still removes this durable state
    // immediately afterward. Do not publish the stale row to the UI.
    if (!_eligible(ticket)) return false;
    _publish(updated);
    return true;
  });

  /// Invalidate older jobs before any async work. Clear is queued behind
  /// any already-started write so a late write cannot resurrect old data.
  /// New jobs started after this call may create new history normally.
  Future<void> clear() {
    _epoch++;
    return _serial(() async {
      await _storage.clear();
      _loaded = true;
      _publish(const []);
    });
  }

  @override
  void dispose() {
    _disposed = true;
    _epoch++;
    super.dispose();
  }
}
