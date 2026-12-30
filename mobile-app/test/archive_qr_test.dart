import 'dart:convert';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/archive_qr.dart';
import 'package:p2p_doc_sync_mobile/models.dart';

const token =
    'a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3';
final now = DateTime.utc(2026, 12, 30, 16);
final epoch = now.millisecondsSinceEpoch ~/ 1000;
String envelope({
  String url = 'https://archive.example.com',
  String accessToken = token,
  String schema = archiveConfigurationSchema,
  int? expiry,
  Map<String, Object>? extra,
}) => jsonEncode({
  'schema': schema,
  'server_url': url,
  'device_token': accessToken,
  'expires_at': expiry ?? epoch + 120,
  ...?extra,
});

void main() {
  test(
    'exact QR schema requires HTTPS, valid token and fresh bounded lifetime',
    () {
      final q = ArchiveQrConfiguration.parse(envelope(), now: now);
      expect(q.serverUrl, 'https://archive.example.com');
      expect(q.deviceToken, token);
      expect(
        () => q.requireFresh(now: now.add(const Duration(seconds: 120))),
        throwsFormatException,
      );
      for (final invalid in [
        envelope(url: 'http://127.0.0.1:80'),
        envelope(url: 'https://user:pass@archive.example.com'),
        envelope(url: 'https://archive.example.com?token=abc'),
        envelope(schema: 'p2p-doc-sync/pairing/v2'),
        envelope(accessToken: 'bad'),
        envelope(expiry: epoch),
        envelope(expiry: epoch + 1000),
        envelope(extra: {'admin_token': token}),
        '{"version":2,"token":"$token"}',
      ]) {
        expect(
          () => ArchiveQrConfiguration.parse(invalid, now: now),
          throwsFormatException,
        );
      }
    },
  );
  test(
    'requires server-authenticated independent read session, never admin',
    () {
      final q = ArchiveQrConfiguration.parse(envelope(), now: now);
      q.requireIndependentSession(
        const ArchiveSession(
          admin: false,
          deviceId: 'device',
          canRead: true,
          canUpload: false,
          canDelete: false,
        ),
      );
      expect(
        () => q.requireIndependentSession(
          const ArchiveSession(
            admin: true,
            deviceId: 'admin',
            canRead: true,
            canUpload: true,
            canDelete: true,
          ),
        ),
        throwsFormatException,
      );
      expect(
        () => q.requireIndependentSession(
          const ArchiveSession(
            admin: false,
            deviceId: 'device',
            canRead: false,
            canUpload: false,
            canDelete: false,
          ),
        ),
        throwsFormatException,
      );
    },
  );
}
