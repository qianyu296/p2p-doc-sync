class FileEntry {
  final String relativePath;
  final int sizeBytes;
  final DateTime modifiedAt;
  final bool isDir;

  FileEntry({
    required this.relativePath,
    required this.sizeBytes,
    required this.modifiedAt,
    this.isDir = false,
  });

  factory FileEntry.fromJson(Map<String, dynamic> json) {
    return FileEntry(
      relativePath: json['relative_path'] as String,
      sizeBytes: (json['size_bytes'] as num).toInt(),
      modifiedAt:
          DateTime.tryParse(json['modified_at']?.toString() ?? '') ??
          DateTime.now(),
      isDir: json['is_dir'] as bool? ?? false,
    );
  }

  String get fileName {
    final idx = relativePath.lastIndexOf('/');
    return idx >= 0 ? relativePath.substring(idx + 1) : relativePath;
  }

  String get formattedSize {
    if (sizeBytes < 1024) return '$sizeBytes B';
    if (sizeBytes < 1024 * 1024) {
      return '${(sizeBytes / 1024).toStringAsFixed(1)} KB';
    }
    if (sizeBytes < 1024 * 1024 * 1024) {
      return '${(sizeBytes / (1024 * 1024)).toStringAsFixed(2)} MB';
    }
    return '${(sizeBytes / (1024 * 1024 * 1024)).toStringAsFixed(2)} GB';
  }
}

class QuotaStatus {
  final int usedBytes;
  final int limitBytes;
  final bool warningReached;
  final bool isFull;

  QuotaStatus({
    required this.usedBytes,
    required this.limitBytes,
    required this.warningReached,
    required this.isFull,
  });

  factory QuotaStatus.fromJson(Map<String, dynamic> json) {
    return QuotaStatus(
      usedBytes: (json['used_bytes'] as num).toInt(),
      limitBytes: (json['limit_bytes'] as num).toInt(),
      warningReached: json['warning_reached'] as bool? ?? false,
      isFull: json['is_full'] as bool? ?? false,
    );
  }

  double get ratio =>
      limitBytes == 0 ? 1.0 : (usedBytes / limitBytes).clamp(0.0, 1.0);
}

class PeerStatus {
  final String deviceId;
  final String irohNodeId;
  final bool online;
  final DateTime lastSeen;
  final int wire;
  final List<String> directAddrs;
  final String? relayUrl;

  PeerStatus({
    required this.deviceId,
    required this.irohNodeId,
    required this.online,
    required this.lastSeen,
    this.wire = 0,
    this.directAddrs = const [],
    this.relayUrl,
  });

  factory PeerStatus.fromJson(Map<String, dynamic> json) {
    final hints = json['reachability'] as Map<String, dynamic>?;
    return PeerStatus(
      deviceId: json['device_id'] as String? ?? '',
      irohNodeId: json['iroh_node_id'] as String? ?? '',
      online: json['online'] as bool? ?? false,
      lastSeen:
          DateTime.tryParse(json['last_seen']?.toString() ?? '') ??
          DateTime.fromMillisecondsSinceEpoch(0),
      wire: hints?['wire'] as int? ?? 0,
      directAddrs: List<String>.from(
        hints?['direct_addrs'] as List? ?? const [],
      ),
      relayUrl: hints?['relay_url'] as String?,
    );
  }
}

class LanQrPayload {
  final int version;
  final String deviceName;
  final String irohNodeId;
  final List<String> lanAddrs;
  final String token;
  final String? serverUrl;

  LanQrPayload({
    required this.version,
    required this.deviceName,
    required this.irohNodeId,
    required this.lanAddrs,
    required this.token,
    this.serverUrl,
  });

  factory LanQrPayload.fromJson(Map<String, dynamic> json) {
    return LanQrPayload(
      version: (json['version'] as num?)?.toInt() ?? 1,
      deviceName: json['device_name'] as String? ?? 'Windows-PC',
      irohNodeId: json['iroh_node_id'] as String? ?? '',
      lanAddrs: (json['lan_addrs'] as List<dynamic>? ?? const [])
          .map((e) => e.toString())
          .toList(),
      token: json['token'] as String? ?? '',
      serverUrl: json['server_url'] as String?,
    );
  }

  Map<String, dynamic> toJson() => {
    'version': version,
    'device_name': deviceName,
    'iroh_node_id': irohNodeId,
    'lan_addrs': lanAddrs,
    'token': token,
    if (serverUrl != null) 'server_url': serverUrl,
  };
}

class CleanupSettings {
  final bool autoCleanupEnabled;
  final int retentionDays;

  CleanupSettings({
    required this.autoCleanupEnabled,
    required this.retentionDays,
  });

  factory CleanupSettings.fromJson(Map<String, dynamic> json) {
    return CleanupSettings(
      autoCleanupEnabled: json['auto_cleanup_enabled'] as bool? ?? false,
      retentionDays: (json['retention_days'] as num?)?.toInt() ?? 3,
    );
  }
}

// The archive credential is independent from the PC's P2P device grant.
class ArchiveSession {
  final bool admin;
  final String? deviceId;
  final bool canRead;
  final bool canUpload;
  final bool canDelete;

  const ArchiveSession({
    required this.admin,
    this.deviceId,
    required this.canRead,
    required this.canUpload,
    required this.canDelete,
  });

  factory ArchiveSession.fromJson(Map<String, dynamic> json) {
    final permissions = json['permissions'] as Map<String, dynamic>;
    return ArchiveSession(
      admin: json['admin'] as bool,
      deviceId: json['device_id'] as String?,
      canRead: permissions['read'] as bool,
      canUpload: permissions['upload'] as bool,
      canDelete: permissions['delete'] as bool,
    );
  }

  bool get mobileAllowed =>
      !admin && deviceId != null && deviceId!.isNotEmpty && canRead;
}

/// Samples of the real transport selected by the Rust QUIC connection.
/// Never infer a successful direct path merely from the attempted route.
class P2pPathObservation {
  final String first;
  final String last;
  final bool observedDirect;
  final bool observedRelay;
  final int samples;
  final int? lastRttMs;

  const P2pPathObservation({
    this.first = 'unknown',
    this.last = 'unknown',
    this.observedDirect = false,
    this.observedRelay = false,
    this.samples = 0,
    this.lastRttMs,
  });

  factory P2pPathObservation.fromJson(Map<String, dynamic>? json) =>
      P2pPathObservation(
        first: json?['first'] as String? ?? 'unknown',
        last: json?['last'] as String? ?? 'unknown',
        observedDirect: json?['observed_direct'] as bool? ?? false,
        observedRelay: json?['observed_relay'] as bool? ?? false,
        samples: json?['samples'] as int? ?? 0,
        lastRttMs: json?['last_rtt_ms'] as int?,
      );

  String get label {
    if (observedDirect && observedRelay) return 'P2P（直连与自建中继切换）';
    if (observedRelay) return '自建中继 P2P';
    if (observedDirect) return '直接 P2P';
    return 'P2P（实际路径暂未确认）';
  }
}

class P2pTransferReceipt {
  final int sizeBytes;
  final int resumedBytes;
  final String sha256;
  final int elapsedMs;
  final int connectMs;
  final P2pPathObservation transport;
  const P2pTransferReceipt({
    required this.sizeBytes,
    required this.sha256,
    this.resumedBytes = 0,
    this.elapsedMs = 0,
    this.connectMs = 0,
    this.transport = const P2pPathObservation(),
  });
  factory P2pTransferReceipt.fromJson(Map<String, dynamic> json) {
    final digest = json['sha256'];
    if (digest is! String || !RegExp(r'^[0-9a-f]{64}$').hasMatch(digest)) {
      throw const FormatException('P2P 文件完整性证明缺失');
    }
    final size = json['size_bytes'];
    final resumed = json['resumed_bytes'] ?? 0;
    if (size is! int ||
        size < 0 ||
        resumed is! int ||
        resumed < 0 ||
        resumed > size) {
      throw const FormatException('P2P 文件传输字节数无效');
    }
    return P2pTransferReceipt(
      sizeBytes: size,
      resumedBytes: resumed,
      sha256: digest,
      elapsedMs: json['elapsed_ms'] as int? ?? 0,
      connectMs: json['connect_ms'] as int? ?? 0,
      transport: P2pPathObservation.fromJson(
        json['transport'] as Map<String, dynamic>?,
      ),
    );
  }
}

class PcListingReceipt {
  final List<FileEntry> files;
  final P2pPathObservation transport;
  const PcListingReceipt(this.files, this.transport);
}
