import 'dart:convert';

import 'api_client.dart';
import 'models.dart';

const archiveConfigurationSchema = 'p2p-doc-sync/archive-config/v1';

/// Short-lived import envelope. Expiry gates import only, not the lifetime
/// of the independent device token after a successful authorized import.
class ArchiveQrConfiguration {
  final String serverUrl, deviceToken;
  final int expiresAt;
  const ArchiveQrConfiguration._(
    this.serverUrl,
    this.deviceToken,
    this.expiresAt,
  );

  factory ArchiveQrConfiguration.parse(String raw, {DateTime? now}) {
    if (raw.length > 4096) throw const FormatException('存档配置二维码过大');
    final Object? decoded;
    try {
      decoded = jsonDecode(raw);
    } catch (_) {
      throw const FormatException('不是有效的存档配置二维码');
    }
    if (decoded is! Map<String, dynamic> ||
        decoded.length != 4 ||
        decoded['schema'] != archiveConfigurationSchema) {
      throw const FormatException('请扫描存档独立凭据二维码，不是 P2P 配对二维码');
    }
    final url = decoded['server_url'],
        token = decoded['device_token'],
        expiry = decoded['expires_at'];
    if (url is! String ||
        token is! String ||
        expiry is! int ||
        url.trim() != url ||
        Uri.tryParse(url)?.scheme != 'https' ||
        !isValidAccessToken(token)) {
      throw const FormatException('二维码必须包含 HTTPS 地址与独立设备凭据');
    }
    validateArchiveSettings(url, token);
    final config = ArchiveQrConfiguration._(url, token, expiry);
    config.requireFresh(now: now);
    return config;
  }

  void requireFresh({DateTime? now}) {
    final seconds = (now ?? DateTime.now()).millisecondsSinceEpoch ~/ 1000;
    // Display validity is 120 seconds. Permit only a small clock difference.
    if (expiresAt <= seconds || expiresAt > seconds + 125) {
      throw const FormatException('存档二维码已过期或时间不匹配，请在电脑重新生成');
    }
  }

  void requireIndependentSession(ArchiveSession session) {
    if (!session.mobileAllowed) {
      throw const FormatException('须使用独立设备读取凭据，不能使用管理员 Token');
    }
  }
}
