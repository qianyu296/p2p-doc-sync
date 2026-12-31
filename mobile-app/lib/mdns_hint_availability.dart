import 'dart:io';
import 'package:flutter/services.dart';

/// Native bridge is not registered by MainActivity. This explicit, ephemeral
/// interface is a prototype for later verified integration only.
enum MdnsHintAvailability { unavailablePendingNativeActivation }

const mdnsHintAvailability =
    MdnsHintAvailability.unavailablePendingNativeActivation;

enum MdnsStartStatus {
  started,
  unsupported,
  permission,
  noUniqueLan,
  inactive,
  invalid,
  busy,
  failed,
}

class MdnsAddressHint {
  final InternetAddress address;
  final int port;
  final int remainingMs;
  const MdnsAddressHint._(this.address, this.port, this.remainingMs);
}

class MdnsHintSnapshot {
  final int epoch, networkHandle;
  final List<MdnsAddressHint> hints;
  const MdnsHintSnapshot._(this.epoch, this.networkHandle, this.hints);
}

class AndroidMdnsHintPrototype {
  static const channel = MethodChannel(
    'com.local.p2p_doc_sync_mobile/mdns_hint_prototype',
  );
  static bool _canonical(String id) =>
      id.length == 64 && RegExp(r'^[0-9a-f]{64}$').hasMatch(id);

  /// No start on construction, no network fallback, no credentials.
  Future<MdnsStartStatus> start(
    String trustedNodeId, {
    required bool explicitOptIn,
  }) async {
    if (!explicitOptIn) return MdnsStartStatus.inactive;
    if (!_canonical(trustedNodeId)) return MdnsStartStatus.invalid;
    try {
      final value = await channel.invokeMethod<String>('start', {
        'nodeId': trustedNodeId,
        'explicitOptIn': true,
      });
      return switch (value) {
        'started' => MdnsStartStatus.started,
        'permission' => MdnsStartStatus.permission,
        'no_unique_lan' => MdnsStartStatus.noUniqueLan,
        'inactive' => MdnsStartStatus.inactive,
        'invalid' => MdnsStartStatus.invalid,
        'busy' => MdnsStartStatus.busy,
        'unsupported' => MdnsStartStatus.unsupported,
        _ => MdnsStartStatus.failed,
      };
    } on MissingPluginException {
      return MdnsStartStatus.unsupported;
    } catch (_) {
      return MdnsStartStatus.failed;
    }
  }

  /// Results only meaningful at the instant of this explicit pull. A future
  /// connector MUST revalidate epoch/Network, bind the actual path, and pin
  /// QUIC NodeId and independent token. Never put these hints in preferences.
  Future<MdnsHintSnapshot?> poll() async {
    try {
      final raw = await channel.invokeMethod<Object?>('poll');
      if (raw is! Map ||
          raw['epoch'] is! int ||
          raw['networkHandle'] is! int ||
          raw['epoch'] <= 0 ||
          raw['networkHandle'] == 0 ||
          raw['hints'] is! List ||
          raw['hints'].length > 16)
        return null;
      final hints = <MdnsAddressHint>[];
      final seen = <String>{};
      for (final item in raw['hints']) {
        if (item is! Map ||
            item['address'] is! String ||
            item['address'].length > 45 ||
            item['address'].contains('%') ||
            item['port'] is! int ||
            item['port'] <= 0 ||
            item['port'] > 65535 ||
            item['remainingMs'] is! int ||
            item['remainingMs'] <= 0 ||
            item['remainingMs'] > 10000)
          return null;
        final address = InternetAddress.tryParse(item['address']);
        if (address == null) return null;
        final bytes = address.rawAddress;
        final isPrivate =
            bytes.length == 4
                ? (bytes[0] == 10 ||
                    bytes[0] == 172 && bytes[1] >= 16 && bytes[1] <= 31 ||
                    bytes[0] == 192 && bytes[1] == 168)
                : bytes.length == 16 && (bytes[0] & 0xfe) == 0xfc;
        if (!isPrivate || !seen.add('${address.address}:${item['port']}'))
          return null;
        hints.add(
          MdnsAddressHint._(address, item['port'], item['remainingMs']),
        );
      }
      return MdnsHintSnapshot._(
        raw['epoch'],
        raw['networkHandle'],
        List.unmodifiable(hints),
      );
    } catch (_) {
      return null;
    }
  }

  void setOnChanged(void Function()? listener) {
    channel.setMethodCallHandler(
      listener == null
          ? null
          : (call) async {
            if (call.method == 'hintsChanged' && call.arguments == null)
              listener();
          },
    );
  }

  /// Stop is not proof of OS cleanup if callback acknowledgement is pending.
  Future<bool> stop() async {
    try {
      return await channel.invokeMethod<String>('stop') == 'stopped';
    } catch (_) {
      return false;
    }
  }
}
