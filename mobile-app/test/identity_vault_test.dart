import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:p2p_doc_sync_mobile/identity_vault.dart';

class FakeVault {
  String? secret;
  bool marker = false;
  bool failWrite = false;
  bool failMarker = false;
  int writes = 0;

  IdentityVault adapter() => IdentityVault(
    readSecret: () async => secret,
    writeSecret: (value) async {
      if (failWrite) throw StateError('write failed');
      secret = value;
      writes++;
    },
    readMarker: () async => marker,
    writeMarker: () async {
      if (failMarker) throw StateError('marker failed');
      marker = true;
    },
  );
}

void main() {
  test('one random identity is committed then reused on restart', () async {
    final storage = FakeVault();
    final vault = storage.adapter();
    final both = await Future.wait([
      vault.loadOrCreate(),
      vault.loadOrCreate(),
    ]);
    expect(both.first.length, 32);
    expect(both.first, orderedEquals(both.last));
    expect(storage.writes, 1);
    expect(storage.marker, true);
    expect(await storage.adapter().loadOrCreate(), orderedEquals(both.first));
  });

  test(
    'missing key after enrollment fails closed and is not recreated',
    () async {
      final storage = FakeVault()..marker = true;
      await expectLater(
        storage.adapter().loadOrCreate(),
        throwsFormatException,
      );
      expect(storage.writes, 0);
    },
  );

  test('corrupt key is rejected and left unchanged', () async {
    final storage = FakeVault()..secret = base64Encode([1, 2]);
    final original = storage.secret;
    await expectLater(storage.adapter().loadOrCreate(), throwsFormatException);
    expect(storage.secret, original);
    expect(storage.writes, 0);
  });

  test(
    'write failure prevents identity initialization; retry is safe',
    () async {
      final storage = FakeVault()..failWrite = true;
      await expectLater(storage.adapter().loadOrCreate(), throwsStateError);
      expect(storage.secret, isNull);
      expect(storage.marker, false);
      storage.failWrite = false;
      expect((await storage.adapter().loadOrCreate()).length, 32);
    },
  );

  test('marker failure does not lose a committed key', () async {
    final storage = FakeVault()..failMarker = true;
    await expectLater(storage.adapter().loadOrCreate(), throwsStateError);
    expect(storage.secret, isNotNull);
    final existing = base64Decode(storage.secret!);
    storage.failMarker = false;
    expect(await storage.adapter().loadOrCreate(), orderedEquals(existing));
    expect(storage.writes, 1);
  });
}
