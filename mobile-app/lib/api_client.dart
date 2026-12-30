import 'dart:convert';
import 'dart:io';

import 'package:http/http.dart' as http;
import 'package:crypto/crypto.dart';

import 'models.dart';

/// Keep this bootstrap format in sync with Rust's shared-core protocol.
bool isValidAccessToken(String token) =>
    token.length >= 43 &&
    token.length <= 128 &&
    token.codeUnits.every(
      (b) =>
          (b >= 48 && b <= 57) ||
          (b >= 65 && b <= 90) ||
          (b >= 97 && b <= 122) ||
          b == 45 ||
          b == 95,
    ) &&
    token.codeUnits.toSet().length >= 12;

void validateArchiveUrl(String value) {
  final uri = Uri.tryParse(value);
  if (uri == null ||
      !uri.hasAuthority ||
      uri.host.isEmpty ||
      uri.userInfo.isNotEmpty ||
      uri.hasQuery ||
      uri.hasFragment) {
    throw const FormatException('服务器地址无效或包含不允许的凭据、参数');
  }
  final address = InternetAddress.tryParse(uri.host);
  if (uri.scheme != 'https' &&
      !(uri.scheme == 'http' && address != null && address.isLoopback)) {
    throw const FormatException('远程存档服务器必须使用 HTTPS；HTTP 仅允许本机回环 IP');
  }
}

void validateArchiveSettings(String url, String token) {
  validateArchiveUrl(url);
  if (!isValidAccessToken(token)) {
    throw const FormatException('请配置随机生成的安全访问 Token');
  }
}

class _DigestResult implements Sink<Digest> {
  Digest? value;
  @override
  void add(Digest digest) => value = digest;
  @override
  void close() {}
}

class ArchiveApiClient {
  final String baseUrl;
  final String authToken;

  ArchiveApiClient({required String baseUrl, required this.authToken})
    : baseUrl = baseUrl.replaceAll(RegExp(r'/+$'), '');

  Map<String, String> get _headers {
    validateArchiveSettings(baseUrl, authToken);
    return {'Authorization': 'Bearer $authToken'};
  }

  // Never follow a redirect carrying credentials to another origin or a
  // downgraded HTTP endpoint. The configured HTTPS endpoint must be final.
  Future<http.Response> _request(
    String method,
    String path, {
    String? body,
    Duration timeout = const Duration(seconds: 8),
  }) async {
    final request = http.Request(method, Uri.parse('$baseUrl$path'))
      ..followRedirects = false
      ..headers.addAll(_headers);
    if (body != null) {
      request.headers['Content-Type'] = 'application/json';
      request.body = body;
    }
    final client = http.Client();
    try {
      final response = await client.send(request).timeout(timeout);
      return await http.Response.fromStream(response).timeout(timeout);
    } finally {
      client.close();
    }
  }

  Future<ArchiveSession> getSession() async {
    final response = await _request('GET', '/api/session');
    if (response.statusCode != 200) {
      throw Exception('设备授权验证失败: HTTP ${response.statusCode}');
    }
    return ArchiveSession.fromJson(
      jsonDecode(response.body) as Map<String, dynamic>,
    );
  }

  Future<QuotaStatus> getQuota() async {
    final resp = await _request(
      'GET',
      '/api/quota',
      timeout: const Duration(seconds: 8),
    );
    if (resp.statusCode != 200) {
      throw Exception('获取空间状态失败: HTTP ${resp.statusCode}');
    }
    return QuotaStatus.fromJson(jsonDecode(resp.body) as Map<String, dynamic>);
  }

  Future<List<FileEntry>> listFiles() async {
    final resp = await _request(
      'GET',
      '/api/files',
      timeout: const Duration(seconds: 10),
    );
    if (resp.statusCode != 200) {
      throw Exception('获取文档列表失败: HTTP ${resp.statusCode}');
    }
    final list = jsonDecode(resp.body) as List<dynamic>;
    final files = list
        .map((e) => FileEntry.fromJson(e as Map<String, dynamic>))
        .toList();
    files.sort((a, b) => b.modifiedAt.compareTo(a.modifiedAt));
    return files;
  }

  Future<List<PeerStatus>> listPeers() async {
    final resp = await _request(
      'GET',
      '/api/peers',
      timeout: const Duration(seconds: 8),
    );
    if (resp.statusCode != 200) {
      throw Exception('获取设备在线状态失败: HTTP ${resp.statusCode}');
    }
    final list = jsonDecode(resp.body) as List<dynamic>;
    return list
        .map((e) => PeerStatus.fromJson(e as Map<String, dynamic>))
        .toList();
  }

  Future<File> downloadFile(String relativePath, String destPath) async {
    final encodedPath = relativePath
        .split('/')
        .map(Uri.encodeComponent)
        .join('/');
    final client = http.Client();
    final destination = File(destPath);
    Directory? stagingDir;
    RandomAccessFile? output;
    try {
      final request =
          http.Request(
              'GET',
              Uri.parse('$baseUrl/api/files/download-verified/$encodedPath'),
            )
            ..followRedirects = false
            ..headers.addAll({..._headers, 'Accept-Encoding': 'identity'});
      final resp = await client
          .send(request)
          .timeout(const Duration(seconds: 15));
      if (resp.statusCode != 200) {
        throw Exception('下载失败: HTTP ${resp.statusCode}');
      }

      final protocol = resp.headers['x-p2p-integrity'];
      final expectedSize = int.tryParse(resp.headers['x-p2p-file-size'] ?? '');
      if (protocol != 'sha256-trailer-v1' ||
          expectedSize == null ||
          expectedSize < 0 ||
          expectedSize > 0x7fffffffffffffff - 32 ||
          (resp.contentLength != null &&
              resp.contentLength != expectedSize + 32)) {
        throw const FormatException('存档服务器未提供有效的完整性协议，请更新服务器');
      }
      final digestResult = _DigestResult();
      final hasher = sha256.startChunkedConversion(digestResult);
      final trailer = <int>[];

      await destination.parent.create(recursive: true);
      stagingDir = await destination.parent.createTemp('.p2p-download-');
      final partial = File(
        '${stagingDir.path}${Platform.pathSeparator}download.part',
      );
      final handle = await partial.open(mode: FileMode.write);
      output = handle;
      var received = 0;
      // Timeout only an idle stream, not the total duration of a large download.
      await for (final chunk in resp.stream.timeout(
        const Duration(seconds: 60),
      )) {
        // File body and the mandatory raw 32-byte digest trailer can be
        // split arbitrarily by HTTP. Never write the trailer into the file.
        final remaining = expectedSize - received;
        final dataCount = remaining < chunk.length ? remaining : chunk.length;
        if (dataCount > 0) {
          final data = dataCount == chunk.length
              ? chunk
              : chunk.sublist(0, dataCount);
          hasher.add(data);
          await handle.writeFrom(chunk, 0, dataCount);
          received += dataCount;
        }
        if (dataCount < chunk.length) {
          if (trailer.length + chunk.length - dataCount > 32) {
            throw const FormatException('存档返回了额外无效数据');
          }
          trailer.addAll(chunk.sublist(dataCount));
        }
      }
      hasher.close();
      if (received != expectedSize ||
          trailer.length != 32 ||
          digestResult.value == null) {
        throw const FormatException('下载不完整或缺少 SHA-256 摘要');
      }
      final actual = digestResult.value!.bytes;
      for (var i = 0; i < 32; i++) {
        if (trailer[i] != actual[i]) {
          throw const FormatException('存档文件 SHA-256 内容校验失败');
        }
      }
      await handle.flush();
      await handle.close();
      output = null;
      return await partial.rename(destination.path);
    } finally {
      client.close();
      try {
        await output?.close();
      } finally {
        try {
          if (stagingDir != null && await stagingDir.exists()) {
            await stagingDir.delete(recursive: true);
          }
        } on FileSystemException {
          // Cache cleanup must not hide the original transfer result.
        }
      }
    }
  }

  Future<QuotaStatus> deleteFile(String relativePath) async {
    final encodedPath = relativePath
        .split('/')
        .map(Uri.encodeComponent)
        .join('/');
    final resp = await _request(
      'DELETE',
      '/api/files/$encodedPath',
      timeout: const Duration(seconds: 10),
    );
    if (resp.statusCode != 200) {
      throw Exception('删除失败: HTTP ${resp.statusCode}');
    }
    return QuotaStatus.fromJson(jsonDecode(resp.body) as Map<String, dynamic>);
  }

  Future<CleanupSettings> getCleanupSettings() async {
    final resp = await _request(
      'GET',
      '/api/settings/cleanup',
      timeout: const Duration(seconds: 8),
    );
    if (resp.statusCode != 200) {
      throw Exception('读取清理设置失败: HTTP ${resp.statusCode}');
    }
    return CleanupSettings.fromJson(
      jsonDecode(resp.body) as Map<String, dynamic>,
    );
  }

  Future<CleanupSettings> setCleanupSettings({
    required bool enabled,
    int retentionDays = 3,
  }) async {
    final resp = await _request(
      'POST',
      '/api/settings/cleanup',
      body: jsonEncode({
        'auto_cleanup_enabled': enabled,
        'retention_days': retentionDays,
      }),
    );
    if (resp.statusCode != 200) {
      throw Exception('更新清理设置失败: HTTP ${resp.statusCode}');
    }
    return CleanupSettings.fromJson(
      jsonDecode(resp.body) as Map<String, dynamic>,
    );
  }
}
