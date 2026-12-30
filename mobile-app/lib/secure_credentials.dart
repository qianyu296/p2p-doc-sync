import 'dart:typed_data';
import 'dart:convert';

import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'api_client.dart';
import 'identity_vault.dart';

/// Secure values use the Android Keystore-backed plugin; shared preferences
/// hold only non-secret settings and enrollment markers.
class SecureCredentials {
  static const FlutterSecureStorage _storage = FlutterSecureStorage(
    aOptions: AndroidOptions(
      resetOnError: false,
      migrateOnAlgorithmChange: false,
    ),
  );

  static Future<IdentityVault>? _vault;

  static Future<IdentityVault> _identityVault() async {
    final prefs = await SharedPreferences.getInstance();
    return IdentityVault(
      readSecret: () => _storage.read(key: 'device_identity_v1'),
      writeSecret: (value) =>
          _storage.write(key: 'device_identity_v1', value: value),
      readMarker: () async => prefs.getBool('identity_initialized') ?? false,
      writeMarker: () async {
        if (!await prefs.setBool('identity_initialized', true)) {
          throw const FormatException('设备身份标记无法保存');
        }
      },
    );
  }

  static Future<Uint8List> loadNodeKey() async =>
      (await (_vault ??= _identityVault())).loadOrCreate();

  static String _archiveUrl(String url) => url.replaceAll(RegExp(r'/+$'), '');
  static bool _sameArchiveUrl(Object? a, String b) =>
      a is String && _archiveUrl(a) == _archiveUrl(b);

  // Bind the stored credential to the exact configured URL. If saving a
  // different URL is interrupted, never send its new token to the old origin.
  static Future<String?> loadArchiveToken(
    SharedPreferences prefs,
    String url,
  ) async {
    final saved = await _storage.read(key: 'archive_config_v1');
    final legacy = prefs.getString('auth_token');
    if (saved != null) {
      final record = jsonDecode(saved) as Map<String, dynamic>;
      final token = record['token'];
      if (token is! String || !isValidAccessToken(token)) {
        throw const FormatException('存档凭据损坏');
      }
      if (legacy != null) await prefs.remove('auth_token');
      return _sameArchiveUrl(record['url'], url) ? token : null;
    }
    if (legacy == null) return null;
    try {
      validateArchiveSettings(url, legacy);
    } on FormatException {
      await prefs.remove('auth_token');
      return null;
    }
    await saveArchiveToken(url, legacy, prefs);
    return legacy;
  }

  static Future<void> saveArchiveToken(
    String url,
    String token,
    SharedPreferences prefs,
  ) async {
    validateArchiveSettings(url, token);
    final record = jsonEncode({'url': _archiveUrl(url), 'token': token});
    await _storage.write(key: 'archive_config_v1', value: record);
    if (await _storage.read(key: 'archive_config_v1') != record) {
      throw const FormatException('存档凭据未能安全保存');
    }
    await prefs.remove('auth_token');
  }

  // Only remove a credential verified to belong to this exact configuration.
  static Future<void> removeArchiveTokenIfMatches(
    String url,
    String token,
    SharedPreferences prefs,
  ) async {
    final stored = await _storage.read(key: 'archive_config_v1');
    if (stored != null) {
      Object? record;
      try {
        record = jsonDecode(stored);
      } on FormatException {
        // Corrupt data cannot be proven to match the current credential.
        // Preserve it and allow the normal explicit reconfiguration path.
      }
      if (record is Map<String, dynamic> &&
          _sameArchiveUrl(record['url'], url) &&
          record['token'] == token) {
        await _storage.delete(key: 'archive_config_v1');
      }
    }
    if (_sameArchiveUrl(prefs.getString('server_url'), url) &&
        prefs.getString('auth_token') == token) {
      await prefs.remove('auth_token');
    }
  }

  static String _peerKey(String nodeId) => 'trusted_peer_token_${nodeId}';

  static Future<String?> readPeerToken(String nodeId) =>
      _storage.read(key: _peerKey(nodeId));

  static Future<void> deletePeerToken(String nodeId) =>
      _storage.delete(key: _peerKey(nodeId));

  static Future<void> writePeerToken(String nodeId, String token) async {
    if (!isValidAccessToken(token)) throw const FormatException('配对凭据无效');
    await _storage.write(key: _peerKey(nodeId), value: token);
    if (await _storage.read(key: _peerKey(nodeId)) != token) {
      throw const FormatException('配对凭据未能安全保存');
    }
  }
}
