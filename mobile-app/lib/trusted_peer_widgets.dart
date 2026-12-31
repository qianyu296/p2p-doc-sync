import 'package:flutter/material.dart';
import 'trusted_peer_store.dart';

/// An exact NodeId value is chosen, never a display name. Duplicate labels
/// remain distinguishable by their short public fingerprints.
class TrustedPeerSelector extends StatelessWidget {
  final List<TrustedPeerSummary> peers;
  final String? selectedNodeId;
  final ValueChanged<String>? onSelected;
  const TrustedPeerSelector({
    super.key,
    required this.peers,
    required this.selectedNodeId,
    required this.onSelected,
  });
  @override
  Widget build(BuildContext context) => Card(
    child: Padding(
      padding: const EdgeInsets.fromLTRB(12, 8, 12, 8),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          const Text('可信电脑', style: TextStyle(fontWeight: FontWeight.w600)),
          DropdownButton<String>(
            key: const ValueKey('trusted-peer-selector'),
            isExpanded: true,
            value: selectedNodeId,
            hint: const Text('选择可信电脑'),
            onChanged:
                onSelected == null
                    ? null
                    : (id) {
                      if (id != null) onSelected!(id);
                    },
            items: [
              for (final peer in peers)
                DropdownMenuItem(
                  value: peer.metadata.nodeId,
                  child: Text(
                    '${peer.metadata.displayName} · ${peer.metadata.shortenedId}',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
            ],
          ),
        ],
      ),
    ),
  );
}

class TrustedPeerManagementCard extends StatelessWidget {
  final TrustedPeerSummary peer;
  final bool selected, busy, canForget;
  final int pending;
  final VoidCallback? onSelect, onForget;
  const TrustedPeerManagementCard({
    super.key,
    required this.peer,
    required this.selected,
    required this.busy,
    required this.canForget,
    required this.pending,
    this.onSelect,
    this.onForget,
  });
  @override
  Widget build(BuildContext context) {
    final p = peer.metadata;
    return Card(
      child: ExpansionTile(
        key: ValueKey('trusted-peer-${p.nodeId}'),
        leading: Icon(selected ? Icons.check_circle_outline : Icons.computer),
        title: Text(
          p.displayName,
          maxLines: 2,
          overflow: TextOverflow.ellipsis,
        ),
        subtitle: Text(
          '${selected ? '当前选中 · ' : ''}${peer.credentialAvailable ? '已保存可信授权' : '凭据不可用，需重新配对'}\n${p.shortenedId}',
        ),
        children: [
          Padding(
            padding: const EdgeInsets.all(12),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                const Text(
                  '配对详情',
                  style: TextStyle(fontWeight: FontWeight.w600),
                ),
                SelectableText(
                  '设备公钥：${p.nodeId}\n局域网地址：${p.lanAddrs.join(', ')}',
                ),
                const SizedBox(height: 8),
                const Text('本机可信配对仅用于浏览和下载；不会修改电脑文件。'),
                if (pending > 0) Text('有 $pending 项传输尚未停止，请先在「传输」中取消或等待完成。'),
                Wrap(
                  spacing: 8,
                  runSpacing: 8,
                  children: [
                    if (!selected)
                      FilledButton(
                        onPressed: busy ? null : onSelect,
                        child: const Text('选择此电脑'),
                      ),
                    OutlinedButton(
                      key: ValueKey('forget-peer-${p.nodeId}'),
                      onPressed: busy || !canForget ? null : onForget,
                      child: const Text('解除本机配对'),
                    ),
                  ],
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}
