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
    final resp = await http
        .get(
          Uri.parse('$baseUrl/api/files/download/$encodedPath'),
          headers: _headers,
        )
        .timeout(const Duration(seconds: 60));
    if (resp.statusCode != 200) {
      throw Exception('下载失败: HTTP ${resp.statusCode}');
    }
    final file = File(destPath);
    await file.parent.create(recursive: true);
    await file.writeAsBytes(resp.bodyBytes);
    return file;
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
