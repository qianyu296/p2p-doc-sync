import 'dart:io';

import 'api_client.dart';
import 'models.dart';

/// One candidate connection, in preference order. A P2P route indicates the
/// addressing strategy we attempted, not proof of the actual QUIC network path.
class DownloadCandidate {
  final String route;
  final String? nodeId;
  final List<String> lanAddrs;
  final String token;

  const DownloadCandidate(
    this.route, {
    this.nodeId,
    this.lanAddrs = const [],
    this.token = '',
  });
}

String _normalizeServer(String url) =>
    url.trim().replaceAll(RegExp(r'/+$'), '');

/// Do not choose another online computer just because it was first in the
/// heartbeat list. A restarted PC can have a new iroh ID, so only accept its
/// stable device ID when it is registered at the paired server.
PeerStatus? selectOnlinePeer(
  List<PeerStatus> peers,
  LanQrPayload? paired,
  String serverUrl,
) {
  final online = peers
      .where((p) => p.online && p.irohNodeId.isNotEmpty)
      .toList();
  if (paired == null) return online.length == 1 ? online.single : null;

  final sameNode = online
      .where((p) => p.irohNodeId == paired.irohNodeId)
      .toList();
  if (sameNode.length == 1) return sameNode.single;
  if (paired.serverUrl == null ||
      _normalizeServer(paired.serverUrl!) != _normalizeServer(serverUrl)) {
    return null;
  }
  final sameDevice = online
      .where((p) => p.deviceId == paired.deviceName)
      .toList();
  return sameDevice.length == 1 ? sameDevice.single : null;
}

/// LAN address hints first, registered WAN node second, archive last.
/// A paired device is never silently replaced by an unrelated online peer.
List<DownloadCandidate> planDownloadRoutes({
  required bool rustAvailable,
  required LanQrPayload? paired,
  required List<PeerStatus> onlinePeers,
  required String serverUrl,
  required String serverToken,
}) {
  final routes = <DownloadCandidate>[];
  if (rustAvailable) {
    if (paired != null &&
        paired.irohNodeId.isNotEmpty &&
        paired.token.isNotEmpty &&
        paired.lanAddrs.isNotEmpty) {
      routes.add(
        DownloadCandidate(
          'LanDirect',
          nodeId: paired.irohNodeId,
          lanAddrs: List.unmodifiable(paired.lanAddrs),
          token: paired.token,
        ),
      );
    }

    final peer = selectOnlinePeer(onlinePeers, paired, serverUrl);
    if (peer != null) {
      final token =
          paired != null &&
              paired.irohNodeId == peer.irohNodeId &&
              paired.token.isNotEmpty
          ? paired.token
          : serverToken;
      if (token.isNotEmpty) {
        routes.add(
          DownloadCandidate('WanP2p', nodeId: peer.irohNodeId, token: token),
        );
      }
    }
  }
  routes.add(const DownloadCandidate('ServerArchive'));
  return routes;
}

typedef P2pTransfer = Future<int> Function({
  required String nodeId,
  required List<String> lanAddrs,
  required String token,
  required String relativePath,
  required String destPath,
});

/// Download to a fresh destination. If a route fails, discard its partial
/// file before trying the next candidate. Only return after success.
Future<String> downloadWithFallback({
  required List<DownloadCandidate> routes,
  required FileEntry file,
  required String destPath,
  required ArchiveApiClient archive,
  required P2pTransfer p2pTransfer,
  void Function(String route)? onAttempt,
}) async {
  final destination = File(destPath);
  final failures = <String>[];
  for (final candidate in routes) {
    onAttempt?.call(candidate.route);
    try {
      if (candidate.nodeId == null) {
        await archive.downloadFile(file.relativePath, destPath);
      } else {
        final copied = await p2pTransfer(
          nodeId: candidate.nodeId!,
          lanAddrs: candidate.lanAddrs,
          token: candidate.token,
          relativePath: file.relativePath,
          destPath: destPath,
        );
        if (copied < 0 || await destination.length() != copied) {
          throw const FileSystemException('P2P 下载大小校验失败');
        }
      }
      return candidate.route;
    } catch (_) {
      // Retain route names, not underlying exceptions that may contain URLs
      // or connection details. Never show a file from a failed attempt.
      failures.add(candidate.route);
      if (await destination.exists()) await destination.delete();
    }
  }
  throw StateError('所有下载链路失败：${failures.join(' → ')}');
}

/// Each preview uses a separate cache directory to avoid same-name collisions.
Future<File> createPreviewDestination(
  Directory tempRoot,
  String fileName,
) async {
  final dir = await tempRoot.createTemp('p2p-preview-');
  final safeName = fileName.replaceAll(RegExp(r'[\\/:*?"<>|\x00-\x1f]'), '_');
  final name = safeName.isEmpty || safeName == '.' || safeName == '..'
      ? 'document'
      : safeName;
  return File('${dir.path}${Platform.pathSeparator}$name');
}
