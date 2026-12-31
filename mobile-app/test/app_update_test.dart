import 'dart:convert';
import 'dart:io';
import 'dart:async';

import 'package:crypto/crypto.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:p2p_doc_sync_mobile/app_update.dart';
import 'package:p2p_doc_sync_mobile/main.dart';

const _base =
    'https://github.com/qianyu296/p2p-doc-sync/releases/download/v0.1.2/';
const _current = InstalledApp('0.1.1', 10002, ['arm64-v8a', 'armeabi-v7a']);
const _hash =
    'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';

Map<String, dynamic> _manifest({
  String version = '0.1.2',
  int code = 10003,
  String? assetUrl,
  String hash = _hash,
  int size = 4096,
}) {
  Map<String, Object> asset(String abi) {
    final name = 'p2p-doc-sync-android-$abi.apk';
    return {
      'name': name,
      'url':
          assetUrl ??
          'https://github.com/qianyu296/p2p-doc-sync/releases/download/v$version/$name',
      'sha256': hash,
      'size': size,
    };
  }

  return {
    'version': version,
    'version_code': code,
    'assets': {'arm64-v8a': asset('arm64-v8a'), 'x86_64': asset('x86_64')},
  };
}

class _Headers implements HttpHeaders {
  final Map<String, String> values;
  _Headers([this.values = const {}]);
  @override
  String? value(String name) => values[name.toLowerCase()];
  @override
  void set(String name, Object value, {bool preserveHeaderCase = false}) {}
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Response extends StreamView<List<int>> implements HttpClientResponse {
  @override
  final int statusCode;
  @override
  final int contentLength;
  @override
  final HttpHeaders headers;
  _Response(
    this.statusCode,
    List<int> data, {
    Map<String, String> headers = const {},
    int? length,
  }) : contentLength = length ?? data.length,
       headers = _Headers(headers),
       super(Stream.value(data));
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Request implements HttpClientRequest {
  final _Response Function() response;
  @override
  bool followRedirects = true;
  @override
  final HttpHeaders headers = _Headers();
  _Request(this.response);
  @override
  Future<HttpClientResponse> close() async {
    expect(followRedirects, isFalse);
    return response();
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Http implements HttpClient {
  final _Response Function(Uri) respond;
  final List<Uri> requests;
  @override
  bool autoUncompress = true;
  @override
  Duration? connectionTimeout;
  _Http(this.respond, this.requests);
  @override
  Future<HttpClientRequest> getUrl(Uri url) async {
    requests.add(url);
    return _Request(() => respond(url));
  }

  @override
  void close({bool force = false}) {}
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Platform extends AndroidUpdatePlatform {
  var installs = 0;
  @override
  Future<InstalledApp> installed() async => _current;
  @override
  Future<InstallResult> install(File apk, AndroidUpdate update) async {
    installs++;
    expect(await apk.length(), update.size);
    expect(
      (await sha256.bind(apk.openRead()).first).toString(),
      update.sha256Hex,
    );
    return InstallResult.installerLaunched;
  }
}

class _ShellService extends AndroidUpdateService {
  int checks = 0, installs = 0;
  bool failSignature = false;
  _ShellService() : super(enabled: true);
  @override
  Future<UpdateCheck> check() async {
    checks++;
    return UpdateCheck(_current, parseAndroidUpdate(_manifest(), _current));
  }

  @override
  Future<InstallResult> downloadAndInstall(
    AndroidUpdate update,
    void Function(int, int) progress,
  ) async {
    installs++;
    progress(update.size ~/ 2, update.size);
    progress(update.size, update.size);
    if (failSignature) throw PlatformException(code: 'signature');
    return InstallResult.permissionRequired;
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('strict stable version checks, device ABI and exact repository URLs', () {
    expect(compareUpdateVersions('0.10.0', '0.9.10'), greaterThan(0));
    expect(
      parseAndroidUpdate(_manifest(version: '0.1.1', code: 10002), _current),
      isNull,
    );
    expect(
      parseAndroidUpdate(_manifest(version: '0.1.0', code: 4001), _current),
      isNull,
    );
    expect(
      parseAndroidUpdate(_manifest(), _current)!.url.toString(),
      '${_base}p2p-doc-sync-android-arm64-v8a.apk',
    );
    final x64 = parseAndroidUpdate(
      _manifest(),
      const InstalledApp('0.1.1', 10002, ['x86_64', 'arm64-v8a']),
    )!;
    expect(x64.abi, 'x86_64');
    for (final invalid in [
      _manifest(version: '0.1.2-rc.1'),
      _manifest(version: '0.1.2', code: 10002),
      _manifest(version: '0.1.1', code: 10003),
      _manifest(assetUrl: 'https://evil.example/app.apk'),
      _manifest(
        assetUrl:
            'https://github.com/other/project/releases/download/v0.1.2/app.apk',
      ),
      _manifest(hash: 'invalid'),
      _manifest(size: 1023),
      _manifest(size: 300 * 1024 * 1024),
    ]) {
      expect(
        () => parseAndroidUpdate(invalid, _current),
        throwsFormatException,
      );
    }
    expect(
      () => parseAndroidUpdate(
        _manifest(),
        const InstalledApp('0.1.1', 10002, ['armeabi-v7a']),
      ),
      throwsFormatException,
    );
  });

  test('download redirect allowlist rejects downgrade/mismatched paths', () {
    const name = 'p2p-doc-sync-android-arm64-v8a.apk';
    for (final uri in [
      'http://github.com/qianyu296/p2p-doc-sync/releases/download/v0.1.2/$name',
      'https://github.com.evil.example/qianyu296/p2p-doc-sync/releases/download/v0.1.2/$name',
      'https://github.com:8443/qianyu296/p2p-doc-sync/releases/download/v0.1.2/$name',
      'https://user@github.com/qianyu296/p2p-doc-sync/releases/download/v0.1.2/$name',
      'https://github.com/qianyu296/other/releases/download/v0.1.2/$name',
      'https://github.com/qianyu296/p2p-doc-sync/releases/download/v0.1.2/something.exe',
    ]) {
      expect(isTrustedUpdateUrl(Uri.parse(uri), name), isFalse);
    }
    expect(
      isTrustedUpdateUrl(
        Uri.parse('https://release-assets.githubusercontent.com/public?a=1'),
        name,
      ),
      isTrue,
    );
    expect(
      isTrustedUpdateUrl(androidUpdateManifestUri, 'android-update.json'),
      isTrue,
    );
  });

  test('manifest check follows authorized GitHub redirects only', () async {
    final calls = <Uri>[];
    final bridge = _Platform();
    final service = AndroidUpdateService(
      enabled: true,
      platform: bridge,
      clientFactory: () => _Http((url) {
        if (url == androidUpdateManifestUri) {
          return _Response(
            302,
            [],
            headers: {'location': '${_base}android-update.json'},
          );
        }
        return _Response(200, utf8.encode(jsonEncode(_manifest())));
      }, calls),
    );
    expect((await service.check()).available!.version, '0.1.2');
    expect(calls.length, 2);
    expect(bridge.installs, 0);

    final bad = AndroidUpdateService(
      enabled: true,
      platform: bridge,
      clientFactory: () => _Http(
        (_) => _Response(
          302,
          [],
          headers: {
            'location': 'https://unrelated.example/android-update.json',
          },
        ),
        calls,
      ),
    );
    final count = calls.length;
    await expectLater(bad.check(), throwsFormatException);
    expect(calls.length, count + 1); // Never requests the unauthorized target.
  });

  test(
    'cached or fresh APK must match exact size and SHA before native installer',
    () async {
      final root = await Directory.systemTemp.createTemp('app-update-test-');
      addTearDown(() => root.delete(recursive: true));
      final payload = List<int>.generate(4096, (i) => i % 256);
      final manifest = _manifest(hash: sha256.convert(payload).toString());
      final update = parseAndroidUpdate(manifest, _current)!;
      final calls = <Uri>[];
      final bridge = _Platform();
      var good = false;
      final service = AndroidUpdateService(
        enabled: true,
        platform: bridge,
        cacheDirectory: () async => root,
        clientFactory: () => _Http(
          (_) => _Response(200, good ? payload : List.filled(4096, 0)),
          calls,
        ),
      );
      await expectLater(
        service.downloadAndInstall(update, (_, __) {}),
        throwsFormatException,
      );
      expect(bridge.installs, 0);
      expect(
        await Directory('${root.path}/app-updates').list().isEmpty,
        isTrue,
      );
      good = true;
      final progress = <int>[];
      expect(
        await service.downloadAndInstall(update, (n, _) => progress.add(n)),
        InstallResult.installerLaunched,
      );
      expect(bridge.installs, 1);
      expect(progress.last, 4096);
      expect(calls.length, 2);
      expect(
        await service.downloadAndInstall(update, (_, __) {}),
        InstallResult.installerLaunched,
      );
      expect(bridge.installs, 2);
      expect(calls.length, 2); // Reuse only after rechecking exact bytes.
    },
  );

  test('native bridge uses actual package metadata and explicit verified-install method', () async {
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    final calls = <MethodCall>[];
    messenger.setMockMethodCallHandler(AndroidUpdatePlatform.channel, (
      call,
    ) async {
      calls.add(call);
      return switch (call.method) {
        'installedInfo' => {
          'version': '0.1.1',
          'versionCode': 10002,
          'abis': ['arm64-v8a'],
        },
        'installVerified' => 'permission_required',
        _ => throw PlatformException(code: 'wrong-method'),
      };
    });
    addTearDown(
      () => messenger.setMockMethodCallHandler(
        AndroidUpdatePlatform.channel,
        null,
      ),
    );
    final bridge = AndroidUpdatePlatform();
    final info = await bridge.installed();
    final update = parseAndroidUpdate(_manifest(), info)!;
    expect(
      await bridge.install(File('/app-update/candidate.apk'), update),
      InstallResult.permissionRequired,
    );
    expect(calls.map((c) => c.method), ['installedInfo', 'installVerified']);
    expect(calls.last.arguments['versionCode'], 10003);
    expect(calls.last.arguments['sha256'], _hash);
    expect(calls.last.arguments['size'], 4096);
  });

  testWidgets(
    'real HomePage automatically checks, shows red dot, requires tap, and preserves old app on failure',
    (tester) async {
      SharedPreferences.setMockInitialValues({});
      FlutterSecureStorage.setMockInitialValues({});
      tester.view.physicalSize = const Size(390, 844);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      final service = _ShellService();
      await tester.pumpWidget(
        MaterialApp(
          theme: docSyncTheme(Brightness.light),
          home: HomePage(updateService: service),
        ),
      );
      await tester.pumpAndSettle();
      expect(service.checks, 1);
      expect(service.installs, 0);
      expect(
        tester
            .widget<Badge>(find.byKey(const ValueKey('app-update-badge')))
            .isLabelVisible,
        isTrue,
      );
      await tester.tap(find.text('我的').last);
      await tester.pumpAndSettle();
      await tester.scrollUntilVisible(
        find.byKey(const ValueKey('app-update-install')),
        140,
        scrollable: find
            .descendant(
              of: find.byKey(const ValueKey('my-settings')),
              matching: find.byType(Scrollable),
            )
            .first,
      );
      await tester.tap(find.byKey(const ValueKey('app-update-check')));
      await tester.pumpAndSettle();
      expect(service.checks, 2);
      expect(service.installs, 0);
      service.failSignature = true;
      await tester.tap(find.byKey(const ValueKey('app-update-install')));
      await tester.pumpAndSettle();
      expect(service.installs, 1);
      expect(find.textContaining('不要卸载旧版'), findsOneWidget);
      service.failSignature = false;
      await tester.tap(find.byKey(const ValueKey('app-update-install')));
      await tester.pumpAndSettle();
      expect(service.installs, 2);
      expect(find.textContaining('允许本应用安装未知来源应用'), findsOneWidget);
      expect(tester.takeException(), isNull);
    },
  );
}
