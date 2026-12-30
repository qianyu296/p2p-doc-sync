import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'download_service.dart';

enum DocumentAction { preview, save, share }

/// The original verified-download receipt is carried to the Android boundary.
/// A path alone (including a private partial/resume file) is never enough.
class VerifiedDocument {
  final String path, sha256Hex;
  final int sizeBytes;

  VerifiedDocument.fromDownload(this.path, DownloadReceipt receipt)
    : sizeBytes = receipt.sizeBytes,
      sha256Hex = receipt.sha256Hex {
    if (sizeBytes < 0 || !RegExp(r'^[0-9a-f]{64}$').hasMatch(sha256Hex)) {
      throw const FormatException('missing verified file receipt');
    }
  }
}

class SavedDocument {
  final String uri, displayName, location;
  const SavedDocument(this.uri, this.displayName, this.location);
}

class AndroidDocumentActions {
  static const channel = MethodChannel(
    'com.local.p2p_doc_sync_mobile/documents',
  );

  Map<String, Object> _args(VerifiedDocument file) => {
    'path': file.path,
    'size': file.sizeBytes,
    'sha256': file.sha256Hex,
  };

  Future<SavedDocument?> save(VerifiedDocument file) async {
    final result = await channel.invokeMapMethod<String, dynamic>(
      'save',
      _args(file),
    );
    if (result?['status'] == 'cancelled') return null;
    final uri = result?['uri'],
        name = result?['displayName'],
        location = result?['location'];
    if (result?['status'] != 'saved' ||
        uri is! String ||
        name is! String ||
        location is! String ||
        Uri.tryParse(uri)?.scheme != 'content') {
      throw const FormatException('unexpected native save result');
    }
    return SavedDocument(uri, name, location);
  }

  Future<void> share(VerifiedDocument file) async {
    if (await channel.invokeMethod<String>('share', _args(file)) !=
        'chooser_launched') {
      throw const FormatException('unexpected native share result');
    }
  }

  Future<void> openSaved(SavedDocument file) =>
      channel.invokeMethod<void>('openSaved', {'uri': file.uri});
}

/// Called only for explicit user-selected save/share actions. A native error
/// never claims success or exposes exception paths/credentials.
Future<void> presentDocumentAction(
  BuildContext context,
  VerifiedDocument document,
  DocumentAction action,
) async {
  final bridge = AndroidDocumentActions();
  try {
    if (action == DocumentAction.share) {
      await bridge.share(document);
      return; // Opening a chooser is not evidence that a third party received it.
    }
    if (action == DocumentAction.save) {
      final saved = await bridge.save(document);
      if (!context.mounted) return;
      if (saved == null) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text('已保存：${saved.displayName}\n位置：${saved.location}，可离线打开'),
          action: SnackBarAction(
            label: '打开文件',
            onPressed: () async {
              try {
                await bridge.openSaved(saved);
              } catch (_) {
                if (context.mounted)
                  ScaffoldMessenger.of(context).showSnackBar(
                    const SnackBar(content: Text('没有可打开此格式的本地应用，请从系统文件管理器查看。')),
                  );
              }
            },
          ),
        ),
      );
    }
  } on PlatformException catch (error) {
    if (!context.mounted) return;
    final message =
        error.code == 'busy'
            ? '已有文件保存或分享任务，请稍后重试。'
            : error.code == 'save_cleanup'
            ? '系统保存失败，且无法确认提供方已清理未完成的文件，请在所选位置检查。'
            : error.code == 'integrity'
            ? '文件缓存完整性验证失败，请重新下载后再操作。'
            : action == DocumentAction.save
            ? '保存失败，未确认文件已写入，请检查存储空间后重试。'
            : '无法打开系统分享，请重新下载或检查本机应用。';
    ScaffoldMessenger.of(
      context,
    ).showSnackBar(SnackBar(content: Text(message)));
  } catch (_) {
    if (context.mounted)
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(const SnackBar(content: Text('当前系统无法完成文件操作，请重试。')));
  }
}

/// The same menu is used for both archive and P2P file listings; deletion
/// remains independently gated and never appears for a P2P read-only file.
class DocumentOperationMenu extends StatelessWidget {
  final bool enabled;
  final ValueChanged<DocumentAction> onAction;
  final VoidCallback? onDelete;
  const DocumentOperationMenu({
    super.key,
    required this.enabled,
    required this.onAction,
    this.onDelete,
  });

  @override
  Widget build(BuildContext context) => PopupMenuButton<String>(
    tooltip: '文件操作',
    enabled: enabled,
    onSelected: (value) {
      if (value == 'save') onAction(DocumentAction.save);
      if (value == 'share') onAction(DocumentAction.share);
      if (value == 'delete') onDelete?.call();
    },
    itemBuilder:
        (_) => [
          const PopupMenuItem(value: 'save', child: Text('保存到手机')),
          const PopupMenuItem(value: 'share', child: Text('分享')),
          if (onDelete != null)
            const PopupMenuItem(value: 'delete', child: Text('移入服务器回收站')),
        ],
  );
}
