import 'dart:convert';
import 'dart:io';

import 'package:http/http.dart' as http;

import 'models.dart';

class ArchiveApiClient {
  final String baseUrl;
  final String authToken;

  ArchiveApiClient({required String baseUrl, required this.authToken})
      : baseUrl = baseUrl.replaceAll(RegExp(r'/+$'), '');

  Map<String, String> get _headers => {
        'Authorization': 'Bearer $authToken',
      };

  Future<QuotaStatus> getQuota() async {
    final resp = await http
        .get(Uri.parse('$baseUrl/api/quota'), headers: _headers)
        .timeout(const Duration(seconds: 8));
    if (resp.statusCode != 200) {
      throw Exception('获取空间状态失败: HTTP ${resp.statusCode}');
    }
    return QuotaStatus.fromJson(
        jsonDecode(resp.body) as Map<String, dynamic>);
  }

  Future<List<FileEntry>> listFiles() async {
    final resp = await http
        .get(Uri.parse('$baseUrl/api/files'), headers: _headers)
        .timeout(const Duration(seconds: 10));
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
    final resp = await http
        .get(Uri.parse('$baseUrl/api/peers'), headers: _headers)
        .timeout(const Duration(seconds: 8));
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
      final request = http.Request(
        'GET',
        Uri.parse('$baseUrl/api/files/download/$encodedPath'),
      )..headers.addAll({..._headers, 'Accept-Encoding': 'identity'});
      final resp = await client.send(request).timeout(const Duration(seconds: 15));
      if (resp.statusCode != 200) {
        throw Exception('下载失败: HTTP ${resp.statusCode}');
      }

      await destination.parent.create(recursive: true);
      stagingDir = await destination.parent.createTemp('.p2p-download-');
      final partial = File('${stagingDir.path}${Platform.pathSeparator}download.part');
      final handle = await partial.open(mode: FileMode.write);
      output = handle;
      var received = 0;
      // Timeout only an idle stream, not the total duration of a large download.
      await for (final chunk in resp.stream.timeout(const Duration(seconds: 60))) {
        // Await each write to provide bounded buffering and backpressure.
        await handle.writeFrom(chunk);
        received += chunk.length;
      }
      if (resp.contentLength != null && received != resp.contentLength) {
        throw Exception('下载不完整: $received / ${resp.contentLength} 字节');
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
    final resp = await http
        .delete(
          Uri.parse('$baseUrl/api/files/$encodedPath'),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 10));
    if (resp.statusCode != 200) {
      throw Exception('删除失败: HTTP ${resp.statusCode}');
    }
    return QuotaStatus.fromJson(
        jsonDecode(resp.body) as Map<String, dynamic>);
  }

  Future<CleanupSettings> getCleanupSettings() async {
    final resp = await http
        .get(Uri.parse('$baseUrl/api/settings/cleanup'), headers: _headers)
        .timeout(const Duration(seconds: 8));
    if (resp.statusCode != 200) {
      throw Exception('读取清理设置失败: HTTP ${resp.statusCode}');
    }
    return CleanupSettings.fromJson(
        jsonDecode(resp.body) as Map<String, dynamic>);
  }

  Future<CleanupSettings> setCleanupSettings(
      {required bool enabled, int retentionDays = 3}) async {
    final resp = await http
        .post(
          Uri.parse('$baseUrl/api/settings/cleanup'),
          headers: {
            ..._headers,
            'Content-Type': 'application/json',
          },
          body: jsonEncode({
            'auto_cleanup_enabled': enabled,
            'retention_days': retentionDays,
          }),
        )
        .timeout(const Duration(seconds: 8));
    if (resp.statusCode != 200) {
      throw Exception('更新清理设置失败: HTTP ${resp.statusCode}');
    }
    return CleanupSettings.fromJson(
        jsonDecode(resp.body) as Map<String, dynamic>);
  }
}
