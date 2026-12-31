import 'dart:io';

import 'api_client.dart';
import 'download_job.dart';
import 'models.dart';
import 'transfer_failure.dart';

/// One candidate connection, in preference order. A P2P route indicates the
/// addressing strategy we attempted, not proof of the actual QUIC network path.
class DownloadCandidate {
  final String route;
  final String? nodeId;
  final List<String> lanAddrs;
  final String token;
  final String? relayUrl;
  final bool useFreshHints;

  const DownloadCandidate(
    this.route, {
    this.nodeId,
    this.lanAddrs = const [],
    this.token = '',
    this.relayUrl,
    this.useFreshHints = false,
  });
}

/// Only a cryptographically matched, currently paired device is a candidate.
/// A display name or archive credential is never proof of device identity.
PeerStatus? selectOnlinePeer(List<PeerStatus> peers, LanQrPayload? paired) {
  if (paired == null || paired.version != 2) return null;
  final matching = peers
      .where(
        (p) =>
            p.online &&
            p.irohNodeId.isNotEmpty &&
            p.irohNodeId == paired.irohNodeId &&
            p.wire == 1 &&
            (p.directAddrs.isNotEmpty || p.relayUrl != null),
      )
      .toList();
  return matching.length == 1 ? matching.single : null;
}

/// Fresh exact-identity hints, short QR-only LAN fallback, then archive. Archive credentials
/// are deliberately not an argument, so they can never leak into P2P.
List<DownloadCandidate> planDownloadRoutes({
  required bool rustAvailable,
  required LanQrPayload? paired,
  required List<PeerStatus> onlinePeers,
}) {
  final routes = <DownloadCandidate>[];
  if (rustAvailable &&
      paired != null &&
      paired.version == 2 &&
      paired.irohNodeId.isNotEmpty &&
      isValidAccessToken(paired.token)) {
    // Fresh, authenticated heartbeat hints go first. Merge cached LAN
    // addresses (within the wire cap) so iroh can select the actual path.
    // Stale QR-only probing remains a short fallback, not a 10s tax.
    final peer = selectOnlinePeer(onlinePeers, paired);
    if (peer != null) {
      final merged = <String>{...peer.directAddrs};
      for (final address in paired.lanAddrs) {
        final colon = address.lastIndexOf(':');
        if (colon <= 0 || merged.length >= 16) continue;
        final host = address
            .substring(0, colon)
            .replaceAll(RegExp(r'^\[|\]$'), '');
        final ip = InternetAddress.tryParse(host);
        final port = int.tryParse(address.substring(colon + 1));
        if (ip != null &&
            !ip.isLoopback &&
            port != null &&
            port > 0 &&
            port <= 65535 &&
            ip.address != '0.0.0.0' &&
            ip.address != '::' &&
            !ip.isMulticast) {
          merged.add(address);
        }
      }
      routes.add(
        DownloadCandidate(
          'WanP2p',
          nodeId: peer.irohNodeId,
          lanAddrs: List.unmodifiable(merged.take(16)),
          relayUrl: peer.relayUrl,
          useFreshHints: true,
          token: paired.token,
        ),
      );
    }
    if (paired.lanAddrs.isNotEmpty) {
      routes.add(
        DownloadCandidate(
          'LanDirect',
          nodeId: paired.irohNodeId,
          lanAddrs: List.unmodifiable(paired.lanAddrs.take(16)),
          token: paired.token,
        ),
      );
    }
  }
  routes.add(const DownloadCandidate('ServerArchive'));
  return routes;
}

typedef P2pTransfer = Future<P2pTransferReceipt> Function({
  required String nodeId,
  required List<String> lanAddrs,
  String? relayUrl,
  required bool useFreshHints,
  required String token,
  required String relativePath,
  required String destPath,
});

typedef P2pProgressTransfer = Future<P2pTransferReceipt> Function({
  required String nodeId,
  required List<String> lanAddrs,
  String? relayUrl,
  required bool useFreshHints,
  required String token,
  required String relativePath,
  required String destPath,
  required void Function(DownloadProgress progress) onProgress,
});

typedef CancellableP2pTransfer = Future<P2pTransferReceipt> Function({
  required String nodeId,
  required List<String> lanAddrs,
  String? relayUrl,
  required bool useFreshHints,
  required String token,
  required String relativePath,
  required String destPath,
  required void Function(DownloadProgress progress) onProgress,
  required DownloadJob job,
});

class DownloadReceipt {
  final String route;
  final int sizeBytes;
  final int elapsedMs;
  final int? attemptElapsedMs;
  final int? archiveResumedBytes;
  final String sha256Hex;
  final List<String> failedRoutes;
  final P2pTransferReceipt? p2p;

  const DownloadReceipt({
    required this.route,
    required this.sizeBytes,
    required this.elapsedMs,
    required this.sha256Hex,
    required this.failedRoutes,
    this.p2p,
    this.attemptElapsedMs,
    this.archiveResumedBytes,
  });

  String get displayLabel {
    final label =
        p2p?.transport.label ??
        (route == 'ServerArchive' ? '服务器 10GB 存档' : 'P2P（实际路径暂未确认）');
    return (p2p?.resumedBytes ?? archiveResumedBytes ?? 0) > 0 ? '$label · 断点续传' : label;
  }
}

/// Download to a fresh destination. If a route fails, discard its partial
/// file before trying the next candidate. Only return after success.
Future<DownloadReceipt> downloadWithFallback({
  required List<DownloadCandidate> routes,
  required FileEntry file,
  required String destPath,
  required ArchiveApiClient? archive,
  required P2pTransfer p2pTransfer,
  void Function(String route)? onAttempt,
  P2pProgressTransfer? p2pProgressTransfer,
  void Function(String route, DownloadProgress progress)? onProgress,
  DownloadJob? job,
  CancellableP2pTransfer? cancellableP2pTransfer,
  bool Function()? isCurrent,
}) async {
  final destination = File(destPath);
  job?.checkpoint();
  // Caller must supply a fresh app-private destination (normally returned
  // by createPreviewDestination). Never overwrite/delete an existing file,
  // directory or symbolic link belonging to the caller.
  if(await FileSystemEntity.type(destPath,followLinks:false)!=FileSystemEntityType.notFound) {
    throw const TransferFailure(TransferFailureKind.storage);
  }
  final failures = <String>[];
  final reasons = <TransferFailureKind>[];
  final timer = Stopwatch()..start();
  for (final candidate in routes) {
    job?.checkpoint();
    if(await FileSystemEntity.type(destPath,followLinks:false)!=FileSystemEntityType.notFound) {
      throw const TransferFailure(TransferFailureKind.storage);
    }
    job?.checkpoint();
    if (isCurrent?.call() == false) throw const TransferFailure(TransferFailureKind.authorization);
    final cancellable = candidate.nodeId == null || cancellableP2pTransfer != null;
    job?.startAttempt(cancellable: cancellable,isCurrent:isCurrent);
    onAttempt?.call(candidate.route);
    // An observer or another owner must not introduce a file in the gap
    // before an attempt starts. This check is outside failure cleanup.
    if(await FileSystemEntity.type(destPath,followLinks:false)!=FileSystemEntityType.notFound) {
      throw const TransferFailure(TransferFailureKind.storage);
    }
    final attemptTimer = Stopwatch()..start();
    var acceptProgress=true;
    var publicationReported=false;
    int? archiveResume;
    void progress(DownloadProgress p) {
      if(acceptProgress && p.valid && job?.cancelRequested != true) {
        if(p.phase==DownloadPhase.published) {
          publicationReported=true;
          if(candidate.nodeId==null) archiveResume=p.resumedBytes;
        }
        try{ onProgress?.call(candidate.route,p); }catch(_){}
      }
    }
    try {
      job?.checkpoint();
      P2pTransferReceipt? transfer;
      String? verifiedDigest;
      if (candidate.nodeId == null) {
        if (archive == null) throw StateError('存档尚未配置');
        if(job == null) {
          await archive.downloadFileWithProgress(file.relativePath,destPath,
            onProgress:progress,onVerifiedDigest:(digest) {verifiedDigest=digest;publicationReported=true;});
        } else {
          await archive.downloadFileWithProgress(file.relativePath,destPath,
            onProgress:progress,onVerifiedDigest:(digest) {verifiedDigest=digest;publicationReported=true;},job:job);
        }
        publicationReported=true;
      } else {
        if(job!=null && cancellableP2pTransfer!=null) {
          transfer=await cancellableP2pTransfer(
            nodeId:candidate.nodeId!,lanAddrs:candidate.lanAddrs,relayUrl:candidate.relayUrl,
            useFreshHints:candidate.useFreshHints,token:candidate.token,relativePath:file.relativePath,
            destPath:destPath,onProgress:progress,job:job);
          job.markPublished();
        } else if(onProgress!=null && p2pProgressTransfer!=null) {
          transfer = await p2pProgressTransfer(
            nodeId:candidate.nodeId!, lanAddrs:candidate.lanAddrs,
            relayUrl:candidate.relayUrl, useFreshHints:candidate.useFreshHints,
            token:candidate.token,relativePath:file.relativePath,destPath:destPath,onProgress:progress,
          );
        } else {
          transfer = await p2pTransfer(
            nodeId: candidate.nodeId!, lanAddrs: candidate.lanAddrs,
            relayUrl: candidate.relayUrl, useFreshHints: candidate.useFreshHints,
            token: candidate.token, relativePath: file.relativePath, destPath: destPath);
        }
        publicationReported=true;
        job?.markPublished();
        if (transfer.sizeBytes < 0 ||
            !RegExp(r'^[0-9a-f]{64}$').hasMatch(transfer.sha256) ||
            await destination.length() != transfer.sizeBytes) {
          throw const TransferFailure(TransferFailureKind.integrity);
        }
      }
      final digest = verifiedDigest ?? transfer?.sha256;
      if (digest == null || !RegExp(r'^[0-9a-f]{64}$').hasMatch(digest)) {
        throw const TransferFailure(TransferFailureKind.integrity);
      }
      job?.markPublished();
      final size=await destination.length();
      if(transfer!=null) progress(DownloadProgress(size,size,transfer.resumedBytes,DownloadPhase.published));
      return DownloadReceipt(route: candidate.route,sizeBytes:size,
        elapsedMs: timer.elapsedMilliseconds,attemptElapsedMs:attemptTimer.elapsedMilliseconds,
        archiveResumedBytes:archiveResume,sha256Hex:digest,
        failedRoutes:List.unmodifiable(failures),p2p:transfer);
    } catch (error) {
      // The worker has exited. Cancellation must never fall through to a
      // different route or delete a successfully published destination.
      if(error is PublishedTransferFailure || publicationReported || job?.published==true) {
        throw const PublishedTransferFailure();
      }
      if(error is TransferCancelled) rethrow;
      if(job?.cancelRequested == true) throw const TransferCancelled(cleanupFailed:true);
      failures.add(candidate.route);
      reasons.add(classifyTransferFailure(error).kind);
      // This was an ordinary failed attempt, not publication, and its
      // initially absent destination belongs to this private job. Never
      // delete an unexpected link or directory.
      final type=await FileSystemEntity.type(destPath,followLinks:false);
      if(type==FileSystemEntityType.file) await destination.delete();
      else if(type!=FileSystemEntityType.notFound) throw const TransferFailure(TransferFailureKind.storage);
    } finally { acceptProgress=false; }
  }
  job?.checkpoint();
  throw DownloadAttemptsException(List.unmodifiable(reasons));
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
