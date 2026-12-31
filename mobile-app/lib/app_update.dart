import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';

const _repoPath = '/qianyu296/p2p-doc-sync/releases/';
const _manifestName = 'android-update.json';
const _maxManifestBytes = 32 * 1024;
const _maxApkBytes = 256 * 1024 * 1024;
const _abis = ['arm64-v8a', 'x86_64'];

final Uri androidUpdateManifestUri = Uri.parse(
  'https://github.com${_repoPath}latest/download/$_manifestName',
);

List<int> _versionParts(String value) {
  final match = RegExp(
    r'^(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$',
  ).firstMatch(value);
  if (match == null) throw const FormatException('invalid stable version');
  return List.generate(3, (i) => int.parse(match.group(i + 1)!));
}

int compareUpdateVersions(String a, String b) {
  final left = _versionParts(a), right = _versionParts(b);
  for (var i = 0; i < left.length; i++) {
    final order = left[i].compareTo(right[i]);
    if (order != 0) return order;
  }
  return 0;
}

/// The initial URLs are repository and asset specific. GitHub's signed CDN
/// redirects may use query strings, but no HTTP downgrade, unrelated repository,
/// arbitrary host, credentials, fragment or non-default port is accepted.
bool isTrustedUpdateUrl(Uri uri, String assetName) {
  if (uri.scheme != 'https' ||
      !uri.hasAuthority ||
      uri.userInfo.isNotEmpty ||
      uri.hasFragment ||
      uri.port != 443 ||
      uri.host.isEmpty)
    return false;
  if (uri.host == 'release-assets.githubusercontent.com' ||
      uri.host == 'objects.githubusercontent.com')
    return true;
  if (uri.host != 'github.com' || uri.hasQuery) return false;
  final segments = uri.pathSegments;
  if (segments.length != 6 ||
      segments[0] != 'qianyu296' ||
      segments[1] != 'p2p-doc-sync' ||
      segments[2] != 'releases' ||
      segments[5] != assetName)
    return false;
  if (segments[3] == 'latest' && segments[4] == 'download') {
    return assetName == _manifestName;
  }
  if (segments[3] != 'download' || !segments[4].startsWith('v')) return false;
  try {
    _versionParts(segments[4].substring(1));
    return true;
  } on FormatException {
    return false;
  }
}

class InstalledApp {
  final String version;
  final int versionCode;
  final List<String> abis;
  const InstalledApp(this.version, this.versionCode, this.abis);

  String? get supportedAbi {
    for (final abi in abis) {
      if (_abis.contains(abi)) return abi;
    }
    return null;
  }
}

class AndroidUpdate {
  final String version, abi, name, sha256Hex;
  final int versionCode, size;
  final Uri url;
  const AndroidUpdate({
    required this.version,
    required this.versionCode,
    required this.abi,
    required this.name,
    required this.url,
    required this.sha256Hex,
    required this.size,
  });
}

/// Return no update for a genuine older/equal stable version. Inconsistent
/// version comparisons, incomplete manifests and untrusted asset URLs are errors.
AndroidUpdate? parseAndroidUpdate(Object? raw, InstalledApp installed) {
  if (raw is! Map<String, dynamic>)
    throw const FormatException('invalid manifest');
  final version = raw['version'];
  final code = raw['version_code'];
  if (version is! String || code is! int || code <= 0 || code > 2100000000) {
    throw const FormatException('invalid version');
  }
  // Validate version syntax even in an older manifest.
  final order = compareUpdateVersions(version, installed.version);
  if (order <= 0 && code <= installed.versionCode) return null;
  if (order <= 0 || code <= installed.versionCode) {
    throw const FormatException('inconsistent version');
  }
  final abi = installed.supportedAbi;
  if (abi == null) throw const FormatException('unsupported ABI');
  final assets = raw['assets'];
  if (assets is! Map<String, dynamic>) throw const FormatException('no assets');
  final value = assets[abi];
  if (value is! Map<String, dynamic>)
    throw const FormatException('missing ABI');
  final expectedName = 'p2p-doc-sync-android-$abi.apk';
  final expectedUrl =
      'https://github.com${_repoPath}download/v$version/$expectedName';
  final name = value['name'];
  final url = value['url'];
  final hash = value['sha256'];
  final size = value['size'];
  if (name != expectedName ||
      url != expectedUrl ||
      hash is! String ||
      !RegExp(r'^[0-9a-f]{64}$').hasMatch(hash) ||
      size is! int ||
      size < 1024 ||
      size > _maxApkBytes) {
    throw const FormatException('invalid release asset');
  }
  return AndroidUpdate(
    version: version,
    versionCode: code,
    abi: abi,
    name: expectedName,
    url: Uri.parse(expectedUrl),
    sha256Hex: hash,
    size: size,
  );
}

class UpdateCheck {
  final InstalledApp installed;
  final AndroidUpdate? available;
  const UpdateCheck(this.installed, this.available);
}

enum InstallResult { installerLaunched, permissionRequired }

class AndroidUpdatePlatform {
  static const channel = MethodChannel(
    'com.local.p2p_doc_sync_mobile/app_update',
  );
  Future<InstalledApp> installed() async {
    final result = await channel.invokeMapMethod<String, dynamic>(
      'installedInfo',
    );
    final version = result?['version'];
    final code = result?['versionCode'];
    final abis = result?['abis'];
    if (version is! String ||
        code is! int ||
        abis is! List ||
        abis.any((value) => value is! String)) {
      throw const FormatException('invalid package info');
    }
    return InstalledApp(version, code, abis.cast<String>());
  }

  Future<InstallResult> install(File apk, AndroidUpdate update) async {
    final result = await channel.invokeMethod<String>('installVerified', {
      'path': apk.path,
      'version': update.version,
      'versionCode': update.versionCode,
      'size': update.size,
      'sha256': update.sha256Hex,
    });
    return switch (result) {
      'installer_launched' => InstallResult.installerLaunched,
      'permission_required' => InstallResult.permissionRequired,
      _ => throw const FormatException('invalid installer result'),
    };
  }
}

/// No archive credentials, document metadata or user-configurable endpoint
/// enters the updater's network client. Requests are unauthenticated HTTPS GETs.
class AndroidUpdateService {
  final AndroidUpdatePlatform platform;
  final HttpClient Function() clientFactory;
  final Future<Directory> Function() cacheDirectory;
  final bool enabled;

  AndroidUpdateService({
    AndroidUpdatePlatform? platform,
    HttpClient Function()? clientFactory,
    Future<Directory> Function()? cacheDirectory,
    bool? enabled,
  }) : platform = platform ?? AndroidUpdatePlatform(),
       clientFactory = clientFactory ?? HttpClient.new,
       cacheDirectory = cacheDirectory ?? getTemporaryDirectory,
       enabled = enabled ?? Platform.isAndroid;

  Future<HttpClientResponse> _get(
    HttpClient client,
    Uri url,
    String name,
  ) async {
    var target = url;
    for (var hop = 0; hop <= 5; hop++) {
      if (!isTrustedUpdateUrl(target, name)) {
        throw const FormatException('untrusted update redirect');
      }
      final req = await client
          .getUrl(target)
          .timeout(const Duration(seconds: 15));
      req.followRedirects = false;
      req.headers.set(HttpHeaders.acceptEncodingHeader, 'identity');
      req.headers.set(
        HttpHeaders.userAgentHeader,
        'P2P-Doc-Sync-Android-Updater',
      );
      final response = await req.close().timeout(const Duration(seconds: 20));
      if (const [301, 302, 303, 307, 308].contains(response.statusCode)) {
        final location = response.headers.value(HttpHeaders.locationHeader);
        if (location == null || location.length > 8192 || hop == 5) {
          throw const FormatException('invalid update redirect');
        }
        // Cancel rather than draining an unbounded response.
        await response.listen(null).cancel();
        target = target.resolve(location);
        continue;
      }
      return response;
    }
    throw const FormatException('too many update redirects');
  }

  Future<UpdateCheck> check() async {
    if (!enabled) throw UnsupportedError('Android only');
    final info = await platform.installed();
    final client = clientFactory()
      ..connectionTimeout = const Duration(seconds: 15);
    client.autoUncompress = false;
    try {
      final response = await _get(
        client,
        androidUpdateManifestUri,
        _manifestName,
      );
      if (response.statusCode == 404) {
        // Stable channel may not exist yet (only prereleases were published).
        await response.listen(null).cancel();
        return UpdateCheck(info, null);
      }
      if (response.statusCode != 200 ||
          response.contentLength > _maxManifestBytes) {
        throw const FormatException('invalid manifest response');
      }
      final bytes = <int>[];
      final deadline = DateTime.now().add(const Duration(seconds: 25));
      await for (final chunk in response.timeout(const Duration(seconds: 10))) {
        if (bytes.length + chunk.length > _maxManifestBytes ||
            DateTime.now().isAfter(deadline)) {
          throw const FormatException('manifest too large or slow');
        }
        bytes.addAll(chunk);
      }
      return UpdateCheck(
        info,
        parseAndroidUpdate(jsonDecode(utf8.decode(bytes)), info),
      );
    } finally {
      client.close(force: true);
    }
  }

  Future<bool> _verify(File apk, AndroidUpdate update) async {
    if (!await apk.exists() || await apk.length() != update.size) return false;
    final digest = await sha256.bind(apk.openRead()).first;
    return digest.toString() == update.sha256Hex;
  }

  /// Called only after the user chooses the update. The system package installer
  /// will separately request authorization and confirm the same-signature upgrade.
  Future<InstallResult> downloadAndInstall(
    AndroidUpdate update,
    void Function(int received, int total) onProgress,
  ) async {
    if (!enabled) throw UnsupportedError('Android only');
    // Recheck the installed version and bind the asset identity at use time.
    final info = await platform.installed();
    final expected = parseAndroidUpdate({
      'version': update.version,
      'version_code': update.versionCode,
      'assets': {
        update.abi: {
          'name': update.name,
          'url': update.url.toString(),
          'sha256': update.sha256Hex,
          'size': update.size,
        },
      },
    }, info);
    if (expected == null || expected.abi != update.abi) {
      throw const FormatException('stale update');
    }
    final base = await cacheDirectory();
    final root = Directory('${base.path}/app-updates');
    await root.create(recursive: true);
    final apk = File(
      '${root.path}/candidate-${update.version}-${update.abi}.apk',
    );
    // Keep a verified APK while Android's settings/installer is handling it;
    // a second tap after enabling unknown-app installs can reuse the same file.
    for (final entity in await root.list(followLinks: false).toList()) {
      if (entity is File && entity.path != apk.path) {
        try {
          final age = DateTime.now().difference((await entity.stat()).modified);
          if (age > const Duration(days: 7)) await entity.delete();
        } catch (_) {}
      }
    }
    if (!await _verify(apk, update)) {
      final partial = File('${apk.path}.part');
      final client = clientFactory()
        ..connectionTimeout = const Duration(seconds: 15);
      client.autoUncompress = false;
      IOSink? sink;
      try {
        final response = await _get(client, update.url, update.name);
        if (response.statusCode != 200 ||
            (response.contentLength >= 0 &&
                response.contentLength != update.size)) {
          throw const FormatException('invalid APK response');
        }
        sink = partial.openWrite();
        var received = 0;
        final deadline = DateTime.now().add(const Duration(minutes: 10));
        onProgress(received, update.size);
        await for (final chunk in response.timeout(
          const Duration(seconds: 25),
        )) {
          if (received + chunk.length > update.size ||
              DateTime.now().isAfter(deadline)) {
            throw const FormatException('APK exceeds size or deadline');
          }
          sink.add(chunk);
          // Back-pressure avoids an unbounded unflushed transfer buffer.
          await sink.flush();
          received += chunk.length;
          onProgress(received, update.size);
        }
        await sink.close();
        sink = null;
        if (!await _verify(partial, update)) {
          throw const FormatException('APK integrity failure');
        }
        await partial.rename(apk.path);
      } finally {
        client.close(force: true);
        try {
          await sink?.close();
        } catch (_) {}
        try {
          if (await partial.exists()) await partial.delete();
        } catch (_) {}
      }
    }
    onProgress(update.size, update.size);
    // Native repeats size/digest checks and verifies package ID, version name,
    // version code and signing certificate before exposing the APK to Android.
    return platform.install(apk, update);
  }
}
