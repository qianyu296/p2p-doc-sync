import 'dart:async';
import 'dart:convert';
import 'dart:math';
import 'dart:typed_data';

/// Secret read/write must be implemented by platform-protected storage.
/// Marker is only non-secret metadata and must never contain identity bytes.
class IdentityVault {
  IdentityVault({
    required this.readSecret,
    required this.writeSecret,
    required this.readMarker,
    required this.writeMarker,
  });

  final Future<String?> Function() readSecret;
  final Future<void> Function(String) writeSecret;
  final Future<bool> Function() readMarker;
  final Future<void> Function() writeMarker;
  Future<void> _tail = Future.value();

  /// Serialize first-run initialization. On failures do not create a fresh
  /// identity if a prior marker exists. A successfully committed identity is
  /// reused even if creating its non-secret marker was previously interrupted.
  Future<Uint8List> loadOrCreate() {
    final result = _tail.then((_) => _loadOrCreate());
    _tail = result.then<void>((_) {}, onError: (Object _, StackTrace __) {});
    return result;
  }

  Future<Uint8List> _loadOrCreate() async {
    final stored = await readSecret();
    final exists = await readMarker();
    if (stored != null) {
      final bytes = _decode(stored);
      if (!exists) await writeMarker();
      return bytes;
    }
    if (exists) {
      throw const FormatException('已保存的设备身份缺失；请显式重新配对');
    }
    final random = Random.secure();
    final key = Uint8List.fromList(
      List.generate(32, (_) => random.nextInt(256)),
    );
    final encoded = base64Encode(key);
    try {
      await writeSecret(encoded);
      if (await readSecret() != encoded) {
        throw const FormatException('设备身份未能安全保存');
      }
      await writeMarker();
      return key;
    } catch (_) {
      key.fillRange(0, key.length, 0);
      rethrow;
    }
  }

  static Uint8List _decode(String encoded) {
    final key = base64Decode(encoded);
    if (key.length != 32 || base64Encode(key) != encoded) {
      throw const FormatException('已保存的设备身份损坏');
    }
    return key;
  }
}
