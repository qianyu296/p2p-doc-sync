import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:isolate';

import 'package:ffi/ffi.dart';

import 'models.dart';

typedef _FreeStringC = Void Function(Pointer<Utf8>);
typedef _FreeStringDart = void Function(Pointer<Utf8>);

typedef _VersionC = Pointer<Utf8> Function();
typedef _VersionDart = Pointer<Utf8> Function();

typedef _ParseQrC = Pointer<Utf8> Function(Pointer<Utf8>);
typedef _ParseQrDart = Pointer<Utf8> Function(Pointer<Utf8>);

typedef _SelectRouteC = Pointer<Utf8> Function(
    Bool, Bool, Pointer<Utf8>, Pointer<Utf8>);
typedef _SelectRouteDart = Pointer<Utf8> Function(
    bool, bool, Pointer<Utf8>, Pointer<Utf8>);

typedef _ListFilesC = Pointer<Utf8> Function(
    Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);
typedef _ListFilesDart = Pointer<Utf8> Function(
    Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);

typedef _DownloadFileC = Pointer<Utf8> Function(Pointer<Utf8>, Pointer<Utf8>,
    Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);
typedef _DownloadFileDart = Pointer<Utf8> Function(Pointer<Utf8>,
    Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);

typedef _UploadFileC = Pointer<Utf8> Function(
    Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);
typedef _UploadFileDart = Pointer<Utf8> Function(
    Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);

DynamicLibrary _openLibrary() {
  if (Platform.isAndroid) {
    return DynamicLibrary.open('libmobile_core.so');
  }
  if (Platform.isWindows) {
    return DynamicLibrary.open('mobile_core.dll');
  }
  return DynamicLibrary.process();
}

Map<String, dynamic> _decodeAndFree(
    DynamicLibrary lib, Pointer<Utf8> ptr) {
  final freeFn = lib.lookupFunction<_FreeStringC, _FreeStringDart>(
      'mobile_core_free_string');
  try {
    final raw = ptr.toDartString();
    return jsonDecode(raw) as Map<String, dynamic>;
  } finally {
    freeFn(ptr);
  }
}

/// Bridge to the compiled Rust `mobile-core` shared library (`libmobile_core.so`),
/// reusing `crates/shared-core` (`iroh` QUIC P2P + sandbox + route selection).
class RustBridge {
  static String? getVersion() {
    try {
      final lib = _openLibrary();
      final fn = lib.lookupFunction<_VersionC, _VersionDart>(
          'mobile_core_version');
      final res = _decodeAndFree(lib, fn());
      if (res['ok'] == true && res['data'] is Map) {
        final d = res['data'] as Map<String, dynamic>;
        return '${d['name']} v${d['version']}';
      }
    } catch (_) {
      return null;
    }
    return null;
  }

  static LanQrPayload parseQr(String rawJson) {
    final lib = _openLibrary();
    final fn = lib.lookupFunction<_ParseQrC, _ParseQrDart>(
        'mobile_core_parse_qr');
    final ptr = rawJson.toNativeUtf8();
    try {
      final res = _decodeAndFree(lib, fn(ptr));
      if (res['ok'] == true) {
        return LanQrPayload.fromJson(res['data'] as Map<String, dynamic>);
      }
      throw Exception(res['error'] ?? '二维码解析失败');
    } finally {
      calloc.free(ptr);
    }
  }

  static String selectRoute({
    required bool hasLanPeer,
    required bool pcOnline,
    String deviceId = '',
    String nodeId = '',
  }) {
    final lib = _openLibrary();
    final fn = lib.lookupFunction<_SelectRouteC, _SelectRouteDart>(
        'mobile_core_select_route');
    final devPtr = deviceId.toNativeUtf8();
    final nidPtr = nodeId.toNativeUtf8();
    try {
      final res = _decodeAndFree(lib, fn(hasLanPeer, pcOnline, devPtr, nidPtr));
      if (res['ok'] == true) {
        return res['data'] as String;
      }
      return 'ServerArchive';
    } finally {
      calloc.free(devPtr);
      calloc.free(nidPtr);
    }
  }

  static Future<List<FileEntry>> p2pListFiles({
    required String nodeId,
    required List<String> lanAddrs,
    required String token,
  }) {
    final addrsJson = jsonEncode(lanAddrs);
    return Isolate.run(() {
      final lib = _openLibrary();
      final fn = lib.lookupFunction<_ListFilesC, _ListFilesDart>(
          'mobile_core_p2p_list_files');
      final nidPtr = nodeId.toNativeUtf8();
      final addrsPtr = addrsJson.toNativeUtf8();
      final tokPtr = token.toNativeUtf8();
      try {
        final res = _decodeAndFree(lib, fn(nidPtr, addrsPtr, tokPtr));
        if (res['ok'] == true) {
          final list = res['data'] as List<dynamic>;
          return list
              .map((e) => FileEntry.fromJson(e as Map<String, dynamic>))
              .toList();
        }
        throw Exception(res['error'] ?? 'P2P 获取文件列表失败');
      } finally {
        calloc.free(nidPtr);
        calloc.free(addrsPtr);
        calloc.free(tokPtr);
      }
    });
  }

  static Future<int> p2pDownloadFile({
    required String nodeId,
    required List<String> lanAddrs,
    required String token,
    required String relativePath,
    required String destPath,
  }) {
    final addrsJson = jsonEncode(lanAddrs);
    return Isolate.run(() {
      final lib = _openLibrary();
      final fn = lib.lookupFunction<_DownloadFileC, _DownloadFileDart>(
          'mobile_core_p2p_download_file');
      final nidPtr = nodeId.toNativeUtf8();
      final addrsPtr = addrsJson.toNativeUtf8();
      final tokPtr = token.toNativeUtf8();
      final relPtr = relativePath.toNativeUtf8();
      final destPtr = destPath.toNativeUtf8();
      try {
        final res = _decodeAndFree(
            lib, fn(nidPtr, addrsPtr, tokPtr, relPtr, destPtr));
        if (res['ok'] == true) {
          final data = res['data'] as Map<String, dynamic>;
          return (data['size_bytes'] as num).toInt();
        }
        throw Exception(res['error'] ?? 'P2P 下载失败');
      } finally {
        calloc.free(nidPtr);
        calloc.free(addrsPtr);
        calloc.free(tokPtr);
        calloc.free(relPtr);
        calloc.free(destPtr);
      }
    });
  }

  static Future<String> p2pUploadFile({
    required String nodeId,
    required List<String> lanAddrs,
    required String token,
    required String localPath,
  }) {
    final addrsJson = jsonEncode(lanAddrs);
    return Isolate.run(() {
      final lib = _openLibrary();
      final fn = lib.lookupFunction<_UploadFileC, _UploadFileDart>(
          'mobile_core_p2p_upload_file');
      final nidPtr = nodeId.toNativeUtf8();
      final addrsPtr = addrsJson.toNativeUtf8();
      final tokPtr = token.toNativeUtf8();
      final pathPtr = localPath.toNativeUtf8();
      try {
        final res = _decodeAndFree(lib, fn(nidPtr, addrsPtr, tokPtr, pathPtr));
        if (res['ok'] == true) {
          final data = res['data'] as Map<String, dynamic>;
          return data['saved_path'] as String;
        }
        throw Exception(res['error'] ?? 'P2P 上传失败');
      } finally {
        calloc.free(nidPtr);
        calloc.free(addrsPtr);
        calloc.free(tokPtr);
        calloc.free(pathPtr);
      }
    });
  }
}
