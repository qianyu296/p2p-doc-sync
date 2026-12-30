import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:p2p_doc_sync_mobile/secure_credentials.dart';

const token =
    'a13f78bc92e40d6f99ec874251dbab35c4c3d28ef5fe90b1a8c0304cdc24b6f3';
const archive = 'https://archive.example.test';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  setUp(() {
    SharedPreferences.setMockInitialValues({
      'auth_token': token,
      'server_url': archive,
    });
    FlutterSecureStorage.setMockInitialValues({});
  });

  test('legacy archive token is migrated to secure storage and not reused for a different URL', () async {
    final prefs = await SharedPreferences.getInstance();
    expect(await SecureCredentials.loadArchiveToken(prefs, archive), token);
    expect(prefs.containsKey('auth_token'), isFalse);
    expect(
      await SecureCredentials.loadArchiveToken(
        prefs,
        'https://other.example.test',
      ),
      isNull,
    );
    expect(await SecureCredentials.loadArchiveToken(prefs, archive), token);
  });

  test(
    'saving archive credential never writes token to shared preferences',
    () async {
      final prefs = await SharedPreferences.getInstance();
      await SecureCredentials.saveArchiveToken(archive, token, prefs);
      expect(prefs.containsKey('auth_token'), isFalse);
      expect(await SecureCredentials.loadArchiveToken(prefs, archive), token);
    },
  );

  test(
    'peer credentials are separately keyed and unavailable for another peer',
    () async {
      await SecureCredentials.writePeerToken('deviceA', token);
      expect(await SecureCredentials.readPeerToken('deviceA'), token);
      expect(await SecureCredentials.readPeerToken('deviceB'), isNull);
    },
  );

  test(
    'removal is bound to the same normalized archive URL and exact token',
    () async {
      final prefs = await SharedPreferences.getInstance();
      await SecureCredentials.saveArchiveToken('$archive/', token, prefs);
      await SecureCredentials.removeArchiveTokenIfMatches(
        'https://other.example.test',
        token,
        prefs,
      );
      expect(await SecureCredentials.loadArchiveToken(prefs, archive), token);
      await SecureCredentials.removeArchiveTokenIfMatches(
        archive,
        'wrong',
        prefs,
      );
      expect(await SecureCredentials.loadArchiveToken(prefs, archive), token);
      await SecureCredentials.removeArchiveTokenIfMatches(
        archive,
        token,
        prefs,
      );
      expect(await SecureCredentials.loadArchiveToken(prefs, archive), isNull);
    },
  );
  test('malformed stored credential removal never crashes or deletes an unknown record', () async {
    final prefs = await SharedPreferences.getInstance();
    for (final damaged in ['invalid json', '[]', 'null']) {
      FlutterSecureStorage.setMockInitialValues({'archive_config_v1': damaged});
      await SecureCredentials.removeArchiveTokenIfMatches(
        archive,
        token,
        prefs,
      );
      expect(
        await const FlutterSecureStorage().read(key: 'archive_config_v1'),
        damaged,
      );
    }
  });
}
