import 'dart:async';
import 'dart:io';

import 'package:http/http.dart' as http;

enum TransferFailureKind {
  authorization,
  missing,
  integrity,
  network,
  storage,
  changed,
  busy,
  unavailable,
}

class TransferFailure implements Exception {
  final TransferFailureKind kind;
  const TransferFailure(this.kind);

  factory TransferFailure.httpStatus(int status) =>
      TransferFailure(switch (status) {
        401 || 403 => TransferFailureKind.authorization,
        404 => TransferFailureKind.missing,
        409 || 416 => TransferFailureKind.changed,
        429 || 503 => TransferFailureKind.busy,
        422 => TransferFailureKind.integrity,
        507 => TransferFailureKind.storage,
        408 || 502 || 504 => TransferFailureKind.network,
        _ => TransferFailureKind.unavailable,
      });

  // Translate recognized native reasons; never surface raw exception text,
  // addresses, file paths, tokens or connection details.
  factory TransferFailure.native(Object? reason) {
    final value = reason.toString().toLowerCase();
    if (value.contains('unauthorized') ||
        value.contains('authorization revoked') ||
        value.contains('授权')) {
      return const TransferFailure(TransferFailureKind.authorization);
    }
    if (value.contains('not found or forbidden') ||
        value.contains('file not found')) {
      return const TransferFailure(TransferFailureKind.missing);
    }
    if (value.contains('sha-256') ||
        value.contains('digest') ||
        value.contains('integrity') ||
        value.contains('completion')) {
      return const TransferFailure(TransferFailureKind.integrity);
    }
    if (value.contains('snapshot changed') ||
        value.contains('version changed')) {
      return const TransferFailure(TransferFailureKind.changed);
    }
    if (value.contains('already active') || value.contains('too many')) {
      return const TransferFailure(TransferFailureKind.busy);
    }
    if (value.contains('mobile transfer limit') || value.contains('no space left') ||
        value.contains('disk full') || value.contains('os error 28')) {
      return const TransferFailure(TransferFailureKind.storage);
    }
    if (value.contains('timeout') ||
        value.contains('timed out') ||
        value.contains('超时') ||
        value.contains('connection') ||
        value.contains('interrupted') ||
        value.contains('closed')) {
      return const TransferFailure(TransferFailureKind.network);
    }
    return const TransferFailure(TransferFailureKind.unavailable);
  }

  String get message => switch (kind) {
    TransferFailureKind.authorization => '设备授权失效或无下载权限',
    TransferFailureKind.missing => '文件不存在或已移动',
    TransferFailureKind.integrity => '文件完整性校验失败，未保存损坏文件',
    TransferFailureKind.network => '网络连接中断或超时',
    TransferFailureKind.storage => '文件无法写入或超过单文件10 GiB上限，请检查可用空间',
    TransferFailureKind.changed => '源文件版本已变化，请刷新后重试',
    TransferFailureKind.busy => '文件或服务正忙，请稍后重试',
    TransferFailureKind.unavailable => '当前下载通道不可用',
  };

  @override
  String toString() => message;
}

/// The transport reported publication but its final metadata could not be
/// confirmed. Keep the private output without exposing it or overwriting it
/// with another route. The caller may redownload to a new, unique destination.
class PublishedTransferFailure extends TransferFailure {
  const PublishedTransferFailure() : super(TransferFailureKind.integrity);
  @override
  String get message => '文件已写入私有缓存，但未能确认最终校验信息，未开放预览或分享；请刷新后重新下载';
}

TransferFailure classifyTransferFailure(Object error) {
  if (error is TransferFailure) return error;
  if (error is FormatException)
    return const TransferFailure(TransferFailureKind.integrity);
  if (error is TimeoutException ||
      error is SocketException ||
      error is http.ClientException) {
    return const TransferFailure(TransferFailureKind.network);
  }
  if (error is FileSystemException)
    return const TransferFailure(TransferFailureKind.storage);
  return const TransferFailure(TransferFailureKind.unavailable);
}

class DownloadAttemptsException implements Exception {
  final List<TransferFailureKind> reasons;
  const DownloadAttemptsException(this.reasons);
  @override
  String toString() =>
      '所有下载链路失败：${reasons.toSet().map((kind) => TransferFailure(kind).message).join('；')}';
}

String safeDownloadError(Object error) => error is DownloadAttemptsException
    ? error.toString()
    : classifyTransferFailure(error).message;
