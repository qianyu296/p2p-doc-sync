import 'trusted_peer_store.dart';

/// In-memory cache for a UI's per-PC list / folder / browse state. Selection
/// changes reject old responses; returning to a still-authorized PC may
/// restore its own cache, but neither replacement credentials nor a forget
/// can see the old scope. No file paths or tokens are persisted.
class PeerSourceCache<T> {
  final TrustedPeerStore store;
  final _cache = <String, ({int epoch, T value})>{};
  PeerSourceCache(this.store);

  void _prune() => _cache.removeWhere(
    (id, entry) => !store.hasCredentialEpoch(id, entry.epoch),
  );

  bool write(SelectedPeerSnapshot snapshot, T value) {
    _prune();
    if (!store.isCurrent(snapshot)) return false;
    _cache[snapshot.nodeId] = (
      epoch: snapshot.credentialGeneration,
      value: value,
    );
    return true;
  }

  T? read(SelectedPeerSnapshot snapshot) {
    _prune();
    if (!store.isCurrent(snapshot)) return null;
    final entry = _cache[snapshot.nodeId];
    return entry?.epoch == snapshot.credentialGeneration ? entry!.value : null;
  }

  void invalidate(String nodeId) => _cache.remove(canonicalPeerNodeId(nodeId));
  void clear() => _cache.clear();
}

/// Scope-safe identity for active download/upload deduplication. A selection
/// generation is deliberately NOT part of the key: switching away/back must
/// not launch a second concurrent transfer to the same still-credentialed
/// PC/path. Completion additionally requires store.isCurrent(snapshot).
class PeerTransferKey {
  final String nodeId, relativePath;
  final int credentialGeneration;
  const PeerTransferKey._(
    this.nodeId,
    this.relativePath,
    this.credentialGeneration,
  );

  factory PeerTransferKey.fromSnapshot(
    SelectedPeerSnapshot snapshot,
    String relativePath,
  ) {
    if (relativePath.isEmpty ||
        relativePath.length > 4096 ||
        relativePath
            .split('/')
            .any(
              (part) =>
                  part.isEmpty ||
                  part == '.' ||
                  part == '..' ||
                  part.contains('\\') ||
                  part.contains('\u0000'),
            )) {
      throw const FormatException('文件相对路径无效');
    }
    return PeerTransferKey._(
      snapshot.nodeId,
      relativePath,
      snapshot.credentialGeneration,
    );
  }
  @override
  bool operator ==(Object other) =>
      other is PeerTransferKey &&
      other.nodeId == nodeId &&
      other.relativePath == relativePath &&
      other.credentialGeneration == credentialGeneration;
  @override
  int get hashCode => Object.hash(nodeId, relativePath, credentialGeneration);
  @override
  String toString() => 'PeerTransferKey(redacted)';
}

/// Pure process-only guard around already existing DownloadJob / upload job.
/// Does NOT cancel transport or pretend a switched-away job has stopped.
/// UI should either block an explicit forget while pendingFor(id)>0 or let
/// verified worker cleanup finish (no stale preview/export/retry).
class PeerTransferRegistry<J extends Object> {
  final TrustedPeerStore store;
  final int maxActive;
  final _active = <PeerTransferKey, J>{};
  PeerTransferRegistry(this.store, {this.maxActive = 4}) {
    if (maxActive < 1 || maxActive > 16)
      throw ArgumentError('invalid transfer limit');
  }
  PeerTransferKey? begin(
    SelectedPeerSnapshot snapshot,
    String relativePath,
    J job,
  ) {
    if (!store.isCurrent(snapshot) || _active.length >= maxActive) return null;
    final key = PeerTransferKey.fromSnapshot(snapshot, relativePath);
    if (_active.containsKey(key)) return null;
    _active[key] = job;
    return key;
  }

  bool owns(PeerTransferKey key, J job) => identical(_active[key], job);
  bool mayPresent(SelectedPeerSnapshot snapshot, PeerTransferKey key, J job) =>
      key.nodeId == snapshot.nodeId &&
      key.credentialGeneration == snapshot.credentialGeneration &&
      owns(key, job) &&
      store.isCurrent(snapshot);
  bool finish(PeerTransferKey key, J job) {
    if (!owns(key, job)) return false;
    _active.remove(key);
    return true;
  }

  int pendingFor(String nodeId) {
    final id = canonicalPeerNodeId(nodeId);
    return _active.keys.where((key) => key.nodeId == id).length;
  }

  int get activeCount => _active.length;
}
