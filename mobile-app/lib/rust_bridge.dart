import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:isolate';
import 'dart:typed_data';

import 'package:ffi/ffi.dart';
import 'package:path_provider/path_provider.dart';

import 'models.dart';
import 'download_job.dart';
import 'transfer_failure.dart';

typedef _FreeStringC = Void Function(Pointer<Utf8>);
typedef _FreeStringDart = void Function(Pointer<Utf8>);

typedef _VersionC = Pointer<Utf8> Function();
typedef _VersionDart = Pointer<Utf8> Function();
typedef _SetNodeKeyC = Pointer<Utf8> Function(Pointer<Uint8>, UintPtr);
typedef _SetNodeKeyDart = Pointer<Utf8> Function(Pointer<Uint8>, int);

typedef _ParseQrC = Pointer<Utf8> Function(Pointer<Utf8>);
typedef _ParseQrDart = Pointer<Utf8> Function(Pointer<Utf8>);

typedef _SelectRouteC = Pointer<Utf8> Function(
  Bool,
  Bool,
  Pointer<Utf8>,
  Pointer<Utf8>,
);
typedef _SelectRouteDart = Pointer<Utf8> Function(
  bool,
  bool,
  Pointer<Utf8>,
  Pointer<Utf8>,
);

typedef _ListFilesC = Pointer<Utf8> Function(
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
);
typedef _ListFilesDart = Pointer<Utf8> Function(
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
);

typedef _DownloadFileC = Pointer<Utf8> Function(
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
);
typedef _DownloadFileDart = Pointer<Utf8> Function(
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
);

typedef _NativeProgressC = Void Function(Uint64,Uint64,Uint64,Uint8);
typedef _DownloadProgressFileC = Pointer<Utf8> Function(
  Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,
  Pointer<NativeFunction<_NativeProgressC>>,
);
typedef _DownloadProgressFileDart = Pointer<Utf8> Function(
  Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,
  Pointer<NativeFunction<_NativeProgressC>>,
);

typedef _NativeJobCreateC = Uint64 Function();
typedef _NativeJobCreateDart = int Function();
typedef _NativeJobActionC = Uint8 Function(Uint64);
typedef _NativeJobActionDart = int Function(int);
typedef _CancellableDownloadC = Pointer<Utf8> Function(
  Uint64,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,
  Pointer<NativeFunction<_NativeProgressC>>,
);
typedef _CancellableDownloadDart = Pointer<Utf8> Function(
  int,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,Pointer<Utf8>,
  Pointer<NativeFunction<_NativeProgressC>>,
);

class NativeDownloadJobs {
  final int Function() create;
  final int Function(int) cancel, release;
  const NativeDownloadJobs({required this.create, required this.cancel, required this.release});

  factory NativeDownloadJobs.fromLibrary(DynamicLibrary lib) {
    // Detect the complete ABI on the main isolate before exposing Cancel.
    lib.lookupFunction<_CancellableDownloadC,_CancellableDownloadDart>('mobile_core_p2p_download_resumable_cancellable');
    return NativeDownloadJobs(
      create:lib.lookupFunction<_NativeJobCreateC,_NativeJobCreateDart>('mobile_core_download_job_create'),
      cancel:lib.lookupFunction<_NativeJobActionC,_NativeJobActionDart>('mobile_core_download_job_cancel'),
      release:lib.lookupFunction<_NativeJobActionC,_NativeJobActionDart>('mobile_core_download_job_release'));
  }

  Future<T> run<T>(DownloadJob job,Future<T> Function(int jobId) worker) async {
    job.checkpoint();
    final id=create();
    if(id<=0) throw const TransferFailure(TransferFailureKind.busy);
    try {
      job.bindNative(() => cancel(id)==1);
      // Await real worker completion including cleanup, even after accepted
      // cancellation. The registration is never released while Rust runs.
      return await worker(id);
    } finally {
      job.unbindNative();
      release(id);
    }
  }
}

Exception nativeDownloadError(Map<String,dynamic> response) {
  if(response['code']=='cancelled') return const TransferCancelled();
  if(response['code']=='cancel_cleanup_failed') return const TransferCancelled(cleanupFailed:true);
  return TransferFailure.native(response['error']);
}

typedef _UploadFileC = Pointer<Utf8> Function(
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
);
typedef _UploadFileDart = Pointer<Utf8> Function(
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
  Pointer<Utf8>,
);

DynamicLibrary _openLibrary() {
  if (Platform.isAndroid) {
    return DynamicLibrary.open('libmobile_core.so');
  }
  if (Platform.isWindows) {
    return DynamicLibrary.open('mobile_core.dll');
  }
  return DynamicLibrary.process();
}

Map<String, dynamic> _decodeAndFree(DynamicLibrary lib, Pointer<Utf8> ptr) {
  final freeFn = lib.lookupFunction<_FreeStringC, _FreeStringDart>(
    'mobile_core_free_string',
  );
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
  /// Called once by the app after a successful platform secure-storage read.
  /// The native core refuses identity replacement during the same process.
  static void setNodeKey(Uint8List key) {
    if (key.length != 32) {
      throw const FormatException('设备身份无效');
    }
    final lib = _openLibrary();
    final fn = lib.lookupFunction<_SetNodeKeyC, _SetNodeKeyDart>(
      'mobile_core_set_node_key',
    );
    final buffer = calloc<Uint8>(32);
    try {
      buffer.asTypedList(32).setAll(0, key);
      final response = _decodeAndFree(lib, fn(buffer, 32));
      if (response['ok'] != true) {
        throw const FormatException('设备身份初始化失败');
      }
    } finally {
      buffer.asTypedList(32).fillRange(0, 32, 0);
      calloc.free(buffer);
    }
  }

  static String _relayCall(String symbol, String value) {
    final lib = _openLibrary();
    final fn = lib.lookupFunction<_ParseQrC, _ParseQrDart>(symbol);
    final ptr = value.toNativeUtf8();
    try {
      final result = _decodeAndFree(lib, fn(ptr));
      if (result['ok'] == true) return result['data'] as String;
      throw FormatException(result['error']?.toString() ?? '自建中继配置无效');
    } finally {
      calloc.free(ptr);
    }
  }

  static String validateRelayUrl(String value) =>
      _relayCall('mobile_core_validate_relay_url', value);
  static String setRelayUrl(String value) =>
      _relayCall('mobile_core_set_relay_url', value);
  static String activeRelayUrl() {
    final lib = _openLibrary();
    final fn = lib.lookupFunction<_VersionC, _VersionDart>(
      'mobile_core_active_relay_url',
    );
    final result = _decodeAndFree(lib, fn());
    if (result['ok'] == true) return result['data'] as String;
    throw const FormatException('无法读取当前中继状态');
  }

  static String? localNodeId() {
    try {
      final lib = _openLibrary();
      final fn = lib.lookupFunction<_VersionC, _VersionDart>(
        'mobile_core_local_node_id',
      );
      final result = _decodeAndFree(lib, fn());
      return result['ok'] == true ? result['data'] as String : null;
    } catch (_) {
      return null;
    }
  }

  static String? getVersion() {
    try {
      final lib = _openLibrary();
      final fn = lib.lookupFunction<_VersionC, _VersionDart>(
        'mobile_core_version',
      );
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

  static Future<void> notifyNetworkChanged() => Isolate.run(() {
    final lib = _openLibrary();
    final fn = lib.lookupFunction<_VersionC, _VersionDart>(
      'mobile_core_network_changed',
    );
    final result = _decodeAndFree(lib, fn());
    if (result['ok'] != true) throw StateError('P2P 网络刷新暂不可用');
  });

  /// Scan the private native P2P partial cache in a worker isolate. Existing
  /// older native libraries may not export the optional maintenance ABI.
  static Future<void> pruneResumeCache() async {
    final root = '${(await getTemporaryDirectory()).path}/p2p-resume';
    await Isolate.run(() {
      final lib = _openLibrary();
      _ParseQrDart fn;
      try {
        fn = lib.lookupFunction<_ParseQrC, _ParseQrDart>(
          'mobile_core_prune_resume_cache',
        );
      } on ArgumentError {
        return;
      }
      final path = root.toNativeUtf8();
      try {
        final result = _decodeAndFree(lib, fn(path));
        if (result['ok'] != true) {
          throw StateError('P2P 缓存清理暂不可用');
        }
      } finally {
        calloc.free(path);
      }
    });
  }

  static LanQrPayload parseQr(String rawJson) {
    final lib = _openLibrary();
    final fn = lib.lookupFunction<_ParseQrC, _ParseQrDart>(
      'mobile_core_parse_qr',
    );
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
      'mobile_core_select_route',
    );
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

  static Future<Map<String, dynamic>> requestDevicePairing({
    required String nodeId,
    required List<String> lanAddrs,
    required String invite,
    required String label,
  }) {
    final addrs = jsonEncode(lanAddrs);
    return Isolate.run(() {
      final lib = _openLibrary();
      final fn = lib.lookupFunction<_UploadFileC, _UploadFileDart>(
        'mobile_core_request_device_pairing',
      );
      final n = nodeId.toNativeUtf8(), a = addrs.toNativeUtf8();
      final i = invite.toNativeUtf8(), l = label.toNativeUtf8();
      try {
        final res = _decodeAndFree(lib, fn(n, a, i, l));
        if (res['ok'] == true) return res['data'] as Map<String, dynamic>;
        throw Exception(res['error'] ?? '可信配对申请失败');
      } finally {
        calloc.free(n);
        calloc.free(a);
        calloc.free(i);
        calloc.free(l);
      }
    });
  }

  static Future<Map<String, dynamic>> claimDevicePairing({
    required String nodeId,
    required List<String> lanAddrs,
    required String requestId,
  }) {
    final addrs = jsonEncode(lanAddrs);
    return Isolate.run(() {
      final lib = _openLibrary();
      final fn = lib.lookupFunction<_ListFilesC, _ListFilesDart>(
        'mobile_core_claim_device_pairing',
      );
      final n = nodeId.toNativeUtf8(), a = addrs.toNativeUtf8();
      final r = requestId.toNativeUtf8();
      try {
        final res = _decodeAndFree(lib, fn(n, a, r));
        if (res['ok'] == true) return res['data'] as Map<String, dynamic>;
        throw Exception(res['error'] ?? '领取授权失败');
      } finally {
        calloc.free(n);
        calloc.free(a);
        calloc.free(r);
      }
    });
  }

  static Future<PcListingReceipt> p2pListFiles({
    required String nodeId,
    required List<String> lanAddrs,
    String? relayUrl,
    bool useFreshHints = false,
    required String token,
  }) {
    final addrsJson = useFreshHints
        ? jsonEncode({
            'wire': 1,
            'direct_addrs': lanAddrs,
            'relay_url': relayUrl,
          })
        : jsonEncode(lanAddrs);
    return Isolate.run(() {
      final lib = _openLibrary();
      final fn = lib.lookupFunction<_ListFilesC, _ListFilesDart>(
        'mobile_core_p2p_list_files',
      );
      final nidPtr = nodeId.toNativeUtf8();
      final addrsPtr = addrsJson.toNativeUtf8();
      final tokPtr = token.toNativeUtf8();
      try {
        final res = _decodeAndFree(lib, fn(nidPtr, addrsPtr, tokPtr));
        if (res['ok'] == true) {
          final data = res['data'] as Map<String, dynamic>;
          final list = data['files'] as List<dynamic>;
          return PcListingReceipt(
            list
                .map((e) => FileEntry.fromJson(e as Map<String, dynamic>))
                .toList(),
            P2pPathObservation.fromJson(
              data['transport'] as Map<String, dynamic>?,
            ),
          );
        }
        throw Exception(res['error'] ?? 'P2P 获取文件列表失败');
      } finally {
        calloc.free(nidPtr);
        calloc.free(addrsPtr);
        calloc.free(tokPtr);
      }
    });
  }

  static bool supportsDownloadCancellation() {
    try { NativeDownloadJobs.fromLibrary(_openLibrary()); return true; } catch (_) { return false; }
  }

  static Future<P2pTransferReceipt> p2pDownloadCancellable({
    required String nodeId, required List<String> lanAddrs,
    String? relayUrl, required bool useFreshHints, required String token,
    required String relativePath, required String destPath,
    required void Function(DownloadProgress progress) onProgress, required DownloadJob job,
  }) => p2pDownloadFile(nodeId:nodeId,lanAddrs:lanAddrs,relayUrl:relayUrl,useFreshHints:useFreshHints,
    token:token,relativePath:relativePath,destPath:destPath,onProgress:onProgress,job:job);

  static Future<P2pTransferReceipt> p2pDownloadFile({
    required String nodeId,
    required List<String> lanAddrs,
    String? relayUrl,
    bool useFreshHints = false,
    required String token,
    required String relativePath,
    required String destPath,
    void Function(DownloadProgress progress)? onProgress,
    DownloadJob? job,
  }) async {
    // Named independently from HTTP archive partials; cache survives process
    // restart unless Android evicts app cache.
    job?.checkpoint();
    final cachePath = '${(await getTemporaryDirectory()).path}/p2p-resume';
    job?.checkpoint();
    final addrsJson = useFreshHints
        ? jsonEncode({
            'wire': 1,
            'direct_addrs': lanAddrs,
            'relay_url': relayUrl,
          })
        : jsonEncode(lanAddrs);
    NativeCallable<_NativeProgressC>? listener;
    if (onProgress != null) {
      final observer = onProgress;
      listener = NativeCallable<_NativeProgressC>.listener((int written,int size,int resumed,int phase) {
        if (job?.cancelRequested == true || phase < 0 || phase >= DownloadPhase.values.length) return;
        final p = DownloadProgress(written,size,resumed,DownloadPhase.values[phase]);
        if (p.valid) {
          try { observer(p); } catch (_) {}
        }
      });
    }
    try {
      final address=listener?.nativeFunction.address ?? 0;
      if(job!=null) {
        final jobs=NativeDownloadJobs.fromLibrary(_openLibrary());
        return await jobs.run(job,(id)=>_downloadInWorker(nodeId,addrsJson,token,relativePath,destPath,cachePath,address,id));
      }
      return await _downloadInWorker(nodeId, addrsJson, token, relativePath, destPath,
        cachePath,address,null);
    } finally {
      // Native calls are synchronous in the worker isolate. Once it returns,
      // Rust no longer holds the callback pointer.
      listener?.close();
    }
  }

  // Only sendable primitive values cross the isolate boundary, never the
  // main-isolate NativeCallable or the widget's progress observer.
  static Future<P2pTransferReceipt> _downloadInWorker(
    String nodeId,String addrsJson,String token,String relativePath,String destPath,
    String cachePath,int address,int? jobId,
  ) {
    return Isolate.run(() {
      final lib = _openLibrary();
      _DownloadFileDart? fn;
      _DownloadProgressFileDart? progressFn;
      _CancellableDownloadDart? cancellableFn;
      if(jobId!=null) {
        // Never fall back to a non-cancellable native call for a registered job.
        cancellableFn=lib.lookupFunction<_CancellableDownloadC,_CancellableDownloadDart>('mobile_core_p2p_download_resumable_cancellable');
      } else {
        fn=lib.lookupFunction<_DownloadFileC,_DownloadFileDart>('mobile_core_p2p_download_resumable');
        if(address!=0) {
          try { progressFn=lib.lookupFunction<_DownloadProgressFileC,_DownloadProgressFileDart>('mobile_core_p2p_download_resumable_with_progress'); }
          on ArgumentError { /* Older verified native ABI, no intermediate progress. */ }
        }
      }
      final nidPtr = nodeId.toNativeUtf8();
      final addrsPtr = addrsJson.toNativeUtf8();
      final tokPtr = token.toNativeUtf8();
      final relPtr = relativePath.toNativeUtf8();
      final destPtr = destPath.toNativeUtf8();
      final cachePtr = cachePath.toNativeUtf8();
      try {
        final res = _decodeAndFree(
          lib,
          cancellableFn!=null
              ? cancellableFn(jobId!,nidPtr,addrsPtr,tokPtr,relPtr,destPtr,cachePtr,
                  Pointer<NativeFunction<_NativeProgressC>>.fromAddress(address))
              : progressFn==null
              ? fn!(nidPtr, addrsPtr, tokPtr, relPtr, destPtr, cachePtr)
              : progressFn(nidPtr,addrsPtr,tokPtr,relPtr,destPtr,cachePtr,
                  Pointer<NativeFunction<_NativeProgressC>>.fromAddress(address)),
        );
        if (res['ok'] == true) {
          // Native publishes before returning a success JSON. If the
          // receipt cannot be decoded, never retry/delete that output.
          try { return P2pTransferReceipt.fromJson(res['data'] as Map<String,dynamic>); }
          catch (_) { throw const PublishedTransferFailure(); }
        }
        throw nativeDownloadError(res);
      } finally {
        calloc.free(nidPtr);
        calloc.free(addrsPtr);
        calloc.free(tokPtr);
        calloc.free(relPtr);
        calloc.free(destPtr);
        calloc.free(cachePtr);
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
        'mobile_core_p2p_upload_file',
      );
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
