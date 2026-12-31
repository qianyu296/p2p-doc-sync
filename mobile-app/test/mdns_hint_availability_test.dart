import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/mdns_hint_availability.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final bridge = AndroidMdnsHintPrototype();
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  final calls = <MethodCall>[];
  Object? response;
  setUp(() {
    calls.clear();
    response = null;
    messenger.setMockMethodCallHandler(AndroidMdnsHintPrototype.channel, (
      call,
    ) async {
      calls.add(call);
      return response;
    });
  });
  tearDown(() {
    bridge.setOnChanged(null);
    messenger.setMockMethodCallHandler(AndroidMdnsHintPrototype.channel, null);
  });
  test(
    'prototype stays unregistered; opt-in and canonical ID mandatory',
    () async {
      expect(
        mdnsHintAvailability,
        MdnsHintAvailability.unavailablePendingNativeActivation,
      );
      expect(
        await bridge.start('a' * 64, explicitOptIn: false),
        MdnsStartStatus.inactive,
      );
      expect(
        await bridge.start('A' * 64, explicitOptIn: true),
        MdnsStartStatus.invalid,
      );
      expect(calls, isEmpty);
      response = 'permission';
      expect(
        await bridge.start('a' * 64, explicitOptIn: true),
        MdnsStartStatus.permission,
      );
      expect(calls.single.arguments, {
        'nodeId': 'a' * 64,
        'explicitOptIn': true,
      });
    },
  );
  test(
    'native scope and local expiry shape checked; never hostname lookup',
    () async {
      final valid = {
        'address': '192.168.1.3',
        'port': 4567,
        'remainingMs': 8000,
      };
      response = {
        'epoch': 1,
        'networkHandle': 42,
        'hints': [valid],
      };
      final snapshot = await bridge.poll();
      expect(snapshot!.hints.single.address.address, '192.168.1.3');
      expect(snapshot.epoch, 1);
      for (final bad in [
        {...valid, 'port': 0},
        {...valid, 'remainingMs': 10001},
        {...valid, 'address': 'example.com'},
        {...valid, 'address': '8.8.8.8'},
        {...valid, 'address': 'fe80::1%wlan0'},
        {...valid, 'address': '127.0.0.1'},
      ]) {
        response = {
          'epoch': 1,
          'networkHandle': 42,
          'hints': [bad],
        };
        expect(await bridge.poll(), isNull);
      }
      response = {
        'epoch': 1,
        'networkHandle': 42,
        'hints': [valid, valid],
      };
      expect(await bridge.poll(), isNull);
      response = {
        'epoch': 1,
        'networkHandle': 0,
        'hints': [valid],
      };
      expect(await bridge.poll(), isNull);
      response = 'pending_or_unconfirmed';
      expect(await bridge.stop(), false);
      response = 'stopped';
      expect(await bridge.stop(), true);
    },
  );
  test('no native registration fails closed', () async {
    messenger.setMockMethodCallHandler(AndroidMdnsHintPrototype.channel, null);
    expect(
      await bridge.start('a' * 64, explicitOptIn: true),
      MdnsStartStatus.unsupported,
    );
    expect(await bridge.poll(), isNull);
    expect(await bridge.stop(), false);
  });
}
