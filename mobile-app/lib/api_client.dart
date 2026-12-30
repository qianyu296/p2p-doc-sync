import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:http/http.dart' as http;
import 'package:crypto/crypto.dart';

import 'models.dart';
import 'download_job.dart';
import 'resume_cache_hygiene.dart';
import 'transfer_failure.dart';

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

class HistoryRequestFailure implements Exception {
  final String message;
  const HistoryRequestFailure(this.message);
  @override
  String toString()=>message;
}

class ArchiveApiClient {
  final String baseUrl;
  final String authToken;

  /// App-private cache; a restart may reuse only the same origin, credential
  /// and relative path. The system is allowed to evict this cache.
  final Directory? resumeRoot;
  /// App startup/resume maintenance of the dedicated archive partial root.
  /// Neither open documents nor destination files belong to this root.
  static Future<void> pruneResumeCache(Directory root) async {
    final segments = root.uri.pathSegments.where((segment) => segment.isNotEmpty);
    if (segments.isEmpty || segments.last != 'archive-resume') {
      throw const FormatException('无效的存档续传缓存目录');
    }
    await ArchiveResumeLease.prune(root);
  }


  ArchiveApiClient({
    required String baseUrl,
    required this.authToken,
    this.resumeRoot,
  }) : baseUrl = baseUrl.replaceAll(RegExp(r'/+$'), '');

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
    int? maxResponseBytes,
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
      if(maxResponseBytes==null) {
        return await http.Response.fromStream(response).timeout(timeout);
      }
      final declared=response.contentLength;
      if(declared!=null && declared>maxResponseBytes) {
        throw const HistoryRequestFailure('历史响应过大');
      }
      final bytes=<int>[];
      await for(final chunk in response.stream.timeout(timeout)) {
        if(bytes.length+chunk.length>maxResponseBytes) {
          throw const HistoryRequestFailure('历史响应过大');
        }
        bytes.addAll(chunk);
      }
      return http.Response.bytes(bytes,response.statusCode,headers:response.headers);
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

  void _checkHistoryResponse(http.Response response) {
    if(response.statusCode==200) return;
    final message=switch(response.statusCode) {
      401 || 403 => '没有历史访问权限或设备授权已撤销',
      404 => '历史版本不存在或服务器尚未支持此功能',
      409 => '远端文件已变化，请重新预览',
      507 => '存档或历史空间不足，原文件保持不变',
      429 || 503 => '服务器正在处理其他任务，请稍后重试',
      _ => '历史操作未确认，请刷新查看状态',
    };
    throw HistoryRequestFailure(message);
  }

  Future<ArchiveHistoryPage> listHistory({String? after,String? relativePath}) async {
    if(after!=null&&!isArchiveVersionId(after)) {
      throw const FormatException('历史分页游标无效');
    }
    if(relativePath!=null&&(relativePath.isEmpty||relativePath.length>4096)) {
      throw const FormatException('历史路径无效');
    }
    final query=Uri(queryParameters:{'limit':'30',if(after!=null)'after':after,
      if(relativePath!=null)'path':relativePath}).query;
    final response=await _request('GET','/api/history?$query',
      timeout:const Duration(seconds:30),maxResponseBytes:2*1024*1024);
    _checkHistoryResponse(response);
    return ArchiveHistoryPage.fromJson(jsonDecode(response.body) as Map<String,dynamic>);
  }

  Future<ArchiveRestorePreview> previewHistory(String id) async {
    if(!isArchiveVersionId(id)) throw const FormatException('无效历史版本');
    final response=await _request('GET','/api/history/$id/preview',
      timeout:const Duration(seconds:30),maxResponseBytes:64*1024);
    _checkHistoryResponse(response);
    final preview=ArchiveRestorePreview.fromJson(jsonDecode(response.body) as Map<String,dynamic>);
    if(preview.version.id!=id) throw const FormatException('历史预览与所选版本不一致');
    return preview;
  }

  Future<QuotaStatus> restoreHistory(ArchiveRestorePreview preview) async {
    final id=preview.version.id;
    if(!isArchiveVersionId(id)) throw const FormatException('无效历史版本');
    final response=await _request('POST','/api/history/$id/restore',
      body:jsonEncode({'expected_current':preview.expectedCurrent}),
      timeout:const Duration(minutes:10),maxResponseBytes:64*1024);
    _checkHistoryResponse(response);
    return QuotaStatus.fromJson(jsonDecode(response.body) as Map<String,dynamic>);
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

  Future<File> downloadFile(String relativePath, String destPath) =>
      downloadFileWithProgress(relativePath,destPath);

  Future<File> downloadFileWithProgress(
    String relativePath, String destPath, {
    void Function(DownloadProgress progress)? onProgress,
    void Function(String digest)? onVerifiedDigest,
    DownloadJob? job,
  }) async {
    void report(int bytes,int total,int resumed,DownloadPhase phase) {
      if(job?.cancelRequested == true) return;
      try { onProgress?.call(DownloadProgress(bytes,total,resumed,phase)); }
      catch (_) { /* Progress observers cannot invalidate an otherwise safe download. */ }
    }
    job?.checkpoint();
    final authorization = _headers;
    final encodedPath = relativePath
        .split('/')
        .map(Uri.encodeComponent)
        .join('/');
    final destination = File(destPath);
    await destination.parent.create(recursive: true);
    final key = sha256
        .convert(utf8.encode(jsonEncode([baseUrl, authToken, relativePath])))
        .toString();
    final persistent = resumeRoot != null;
    final dir = persistent
        ? resumeRoot!
        : await destination.parent.createTemp('.p2p-download-');
    ArchiveResumeLease? lease;
    var handleCleanupFailed = false;

    try {
      job?.checkpoint();
      if (persistent) {
        // Validate the destination BEFORE cache maintenance might run. A
        // caller must never place a user-visible document in the cache root.
        var type = await FileSystemEntity.type(dir.path, followLinks: false);
        if (type == FileSystemEntityType.notFound) {
          await dir.create(recursive: true);
          type = await FileSystemEntity.type(dir.path, followLinks: false);
        }
        if (type != FileSystemEntityType.directory) {
          throw const FileSystemException('无效的存档续传缓存目录');
        }
        var cache = await dir.resolveSymbolicLinks();
        var destDir = await destination.parent.resolveSymbolicLinks();
        if (Platform.isWindows) {
          cache = cache.toLowerCase();
          destDir = destDir.toLowerCase();
        }
        if (destDir == cache ||
            destDir.startsWith('$cache${Platform.pathSeparator}')) {
          throw const FormatException('目标文件不能位于续传缓存目录');
        }
      }
      final held = await ArchiveResumeLease.acquire(
        dir, key, maintain: persistent,
      );
      lease = held;
      job?.checkpoint();
      final partial = held.partial;
      final manifest = held.manifest;
      final newManifest = held.newManifest;
      Future<void> discard() => held.discard();
      for (var attempt = 0; attempt < 2; attempt++) {
        job?.checkpoint();
        String? version;
        int? savedSize;
        var offset = 0;
        try {
          if (await partial.exists() && await manifest.exists()) {
            if (await manifest.length() > 4096) {
              throw const FormatException('Invalid partial manifest');
            }
            final saved = jsonDecode(await manifest.readAsString()) as Map;
            version = saved['version'] as String;
            savedSize = saved['size'] as int;
            offset = await partial.length();
            if (!RegExp(r'^[0-9a-f]{64}$').hasMatch(version) ||
                savedSize < 0 ||
                offset > savedSize) {
              throw const FormatException('Invalid partial');
            }
          } else {
            await discard();
          }
        } catch (_) {
          await discard();
          version = null;
          savedSize = null;
          offset = 0;
        }
        job?.checkpoint();
        final client = http.Client();
        final abort = Completer<void>();
        RandomAccessFile? output;
        var invalid = false;
        try {
          job?.bindAbort(() {
            if (!abort.isCompleted) abort.complete();
            client.close();
          });
          job?.checkpoint();
          final request =
              http.AbortableRequest(
                  'GET',
                  Uri.parse(
                    '$baseUrl/api/files/download-verified/$encodedPath',
                  ),
                  abortTrigger: abort.future,
                )
                ..followRedirects = false
                ..headers.addAll({
                  ...authorization,
                  'Accept-Encoding': 'identity',
                });
          if (offset > 0) {
            request.headers['X-P2P-Resume-Offset'] = '$offset';
            request.headers['X-P2P-Resume-Version'] = version!;
          }
          final resp = await client
              .send(request)
              .timeout(const Duration(seconds: 15));
          job?.checkpoint();
          if (offset > 0 &&
              (resp.statusCode == 409 || resp.statusCode == 416)) {
            await discard();
            continue;
          }
          if (resp.statusCode != 200) {
            invalid = [401, 403, 404].contains(resp.statusCode);
            throw TransferFailure.httpStatus(resp.statusCode);
          }
          final expectedSize = int.tryParse(
            resp.headers['x-p2p-file-size'] ?? '',
          );
          if(expectedSize!=null && expectedSize>10*1024*1024*1024){
            invalid=true;
            throw const TransferFailure(TransferFailureKind.storage);
          }
          final returnedOffset = int.tryParse(
            resp.headers['x-p2p-file-offset'] ?? '',
          );
          final returnedVersion = resp.headers['x-p2p-version'];
          if (resp.headers['x-p2p-integrity'] != 'sha256-trailer-v1' ||
              expectedSize == null ||
              expectedSize < 0 ||
              expectedSize > 0x7fffffffffffffff - 32 ||
              returnedOffset != offset ||
              returnedVersion == null ||
              !RegExp(r'^[0-9a-f]{64}$').hasMatch(returnedVersion) ||
              offset > expectedSize ||
              (resp.contentLength != null &&
                  resp.contentLength != expectedSize - offset + 32)) {
            invalid = true;
            throw const FormatException('存档服务器未提供有效的完整性协议，请更新服务器');
          }
          if (offset > 0 &&
              (returnedVersion != version || expectedSize != savedSize)) {
            await discard();
            continue;
          }
          final digestResult = _DigestResult();
          final hasher = sha256.startChunkedConversion(digestResult);
          if (offset > 0) {
            await for (final chunk in partial.openRead(0, offset)) {
              job?.checkpoint();
              hasher.add(chunk);
            }
          } else {
            // Never retain data from a previous version under a new manifest.
            await discard();
            await newManifest.writeAsString(
              jsonEncode({'version': returnedVersion, 'size': expectedSize}),
              flush: true,
            );
            await newManifest.rename(manifest.path);
          }
          job?.checkpoint();
          final handle = await partial.open(
            mode: offset > 0 ? FileMode.append : FileMode.write,
          );
          output = handle;
          job?.checkpoint();
          var received = offset;
          final progressClock=Stopwatch()..start();
          report(received,expectedSize,offset,received==expectedSize?DownloadPhase.verifying:DownloadPhase.receiving);
          job?.checkpoint();
          final trailer = <int>[];
          // Resume may require the server to rehash a large prefix before
          // sending the first suffix byte. No network bytes are retransmitted.
          await for (final chunk in resp.stream.timeout(
            offset > 0
                ? const Duration(minutes: 5)
                : const Duration(seconds: 60),
          )) {
            job?.checkpoint();
            final remaining = expectedSize - received;
            final dataCount = remaining < chunk.length
                ? remaining
                : chunk.length;
            if (dataCount > 0) {
              // Bound each synchronous hashing step and awaited write.
              for (var offsetInChunk = 0; offsetInChunk < dataCount;) {
                job?.checkpoint();
                final end = (offsetInChunk + 64*1024 < dataCount) ? offsetInChunk + 64*1024 : dataCount;
                hasher.add(chunk.sublist(offsetInChunk,end));
                await handle.writeFrom(chunk, offsetInChunk, end);
                job?.checkpoint();
                received += end-offsetInChunk;
                offsetInChunk=end;
              }
              if(received==expectedSize||progressClock.elapsedMilliseconds>=250){
                report(received,expectedSize,offset,received==expectedSize?DownloadPhase.verifying:DownloadPhase.receiving);
                progressClock.reset();
              }
            }
            if (dataCount < chunk.length) {
              if (trailer.length + chunk.length - dataCount > 32) {
                invalid = true;
                throw const FormatException('存档返回了额外无效数据');
              }
              trailer.addAll(chunk.sublist(dataCount));
            }
          }
          job?.checkpoint();
          hasher.close();
          if (received != expectedSize ||
              trailer.length != 32 ||
              digestResult.value == null) {
            // Incomplete body may be resumed; even offset == size requires
            // obtaining and verifying the server's digest.
            throw const FormatException('下载不完整或缺少 SHA-256 摘要');
          }
          final actual = digestResult.value!.bytes;
          var matches = true;
          for (var i = 0; i < 32; i++) {
            if (trailer[i] != actual[i]) matches = false;
          }
          job?.checkpoint();
          await handle.flush();
          job?.checkpoint();
          await handle.close();
          output = null;
          job?.checkpoint();
          if (!matches) {
            await discard();
            if (offset > 0 && attempt == 0) continue;
            throw const FormatException('存档文件 SHA-256 内容校验失败');
          }
          // Same-isolate synchronous cancellation/publication decision.
          job?.beginPublication();
          final published = await partial.rename(destination.path);
          job?.markPublished();
          report(expectedSize,expectedSize,offset,DownloadPhase.published);
          // Publish an export receipt only after the server trailer matched
          // the complete bytes and the private destination rename succeeded.
          onVerifiedDigest?.call(digestResult.value!.toString());
          try {
            await manifest.delete();
          } on FileSystemException {
            // No data remains under this manifest; next request discards it.
          }
          return published;
        } finally {
          job?.unbindAbort();
          client.close();
          try {
            await output?.close();
          } catch (_) {
            if(job?.cancelRequested == true) handleCleanupFailed=true;
            rethrow;
          } finally {
            if (invalid && job?.cancelRequested != true) await discard();
          }
        }
      }
      throw const FormatException('文件版本已变化，请重试下载');
    } catch (error) {
      if(job?.cancelRequested == true) {
        // Only the current held key may be discarded. A competing job's
        // cached bytes or an already-published destination are untouched.
        try { await lease?.discard(); } catch (_) { handleCleanupFailed=true; }
        throw TransferCancelled(cleanupFailed:handleCleanupFailed);
      }
      rethrow;
    } finally {
      final cancelled=job?.cancelRequested == true;
      try {
        await lease?.release(requireClose:cancelled);
      } catch (_) {
        if(cancelled) throw const TransferCancelled(cleanupFailed:true);
      } finally {
        if (!persistent) {
          try {
            await dir.delete(recursive: true);
          } on FileSystemException {
            if(cancelled) throw const TransferCancelled(cleanupFailed:true);
            // Preserve the original transfer result.
          }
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
