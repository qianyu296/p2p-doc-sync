import 'package:flutter/material.dart';

import 'transfer_history.dart';

String historyBytes(num bytes) {
  if (bytes < 1024) return '${bytes.toStringAsFixed(0)} B';
  if (bytes < 1024 * 1024) return '${(bytes / 1024).toStringAsFixed(1)} KiB';
  if (bytes < 1024 * 1024 * 1024)
    return '${(bytes / (1024 * 1024)).toStringAsFixed(2)} MiB';
  return '${(bytes / (1024 * 1024 * 1024)).toStringAsFixed(2)} GiB';
}

String historyRate(double rate) {
  if (rate == 0) return '0 B/s';
  if (rate < 0.1) return '<0.1 B/s';
  if (rate < 10) return '${rate.toStringAsFixed(1)} B/s';
  return '${historyBytes(rate)}/s';
}

String historyElapsed(int ms) =>
    ms < 1000
        ? '$ms ms'
        : ms < 60000
        ? '${(ms / 1000).toStringAsFixed(1)} 秒'
        : '${ms ~/ 60000} 分 ${ms % 60000 ~/ 1000} 秒';

class TransferHistoryPanel extends StatefulWidget {
  final TransferHistoryStore store;
  const TransferHistoryPanel({super.key, required this.store});
  @override
  State<TransferHistoryPanel> createState() => _TransferHistoryPanelState();
}

class _TransferHistoryPanelState extends State<TransferHistoryPanel> {
  bool _clearing = false;
  Future<void> _clear() async {
    if (_clearing) return;
    final confirmed = await showDialog<bool>(
      context: context,
      builder:
          (ctx) => AlertDialog(
            title: const Text('清空最近传输记录？'),
            content: const Text('仅清空此设备的传输统计，不会删除已下载文件、授权或正在传输的任务。'),
            actions: [
              TextButton(
                onPressed: () => Navigator.pop(ctx, false),
                child: const Text('取消'),
              ),
              FilledButton(
                onPressed: () => Navigator.pop(ctx, true),
                child: const Text('清空'),
              ),
            ],
          ),
    );
    if (!mounted || confirmed != true) return;
    setState(() => _clearing = true);
    try {
      await widget.store.clear();
      if (mounted)
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(const SnackBar(content: Text('传输记录已清空')));
    } catch (_) {
      if (mounted)
        ScaffoldMessenger.of(
          context,
        ).showSnackBar(const SnackBar(content: Text('未能清空传输记录，请重试')));
    } finally {
      if (mounted) setState(() => _clearing = false);
    }
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: widget.store,
    builder: (context, _) {
      final entries = widget.store.entries;
      return Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Text(
                '最近已完成 · ${entries.length} 项',
                style: Theme.of(context).textTheme.titleMedium,
              ),
              TextButton.icon(
                key: const ValueKey('clear-transfer-history'),
                onPressed: _clearing ? null : _clear,
                icon: const Icon(Icons.delete_outline),
                label: const Text('清空记录'),
              ),
            ],
          ),
          if (entries.isEmpty)
            const Padding(
              padding: EdgeInsets.symmetric(vertical: 12),
              child: Text('暂无已完成记录'),
            ),
          for (final entry in entries) _HistoryCard(entry: entry),
          Text(
            '本机仅保留最近 20 条 / 7 天的脱敏统计；重启后不显示文件名。不记录路径、凭据或文件哈希。',
            style: Theme.of(context).textTheme.bodySmall,
          ),
        ],
      );
    },
  );
}

class _HistoryCard extends StatelessWidget {
  final TransferHistoryEntry entry;
  const _HistoryCard({required this.entry});
  @override
  Widget build(BuildContext context) {
    final record = entry.record;
    final stamp = record.completedAt.toLocal();
    String pad(int value) => value.toString().padLeft(2, '0');
    final date =
        '${stamp.year}-${pad(stamp.month)}-${pad(stamp.day)} ${pad(stamp.hour)}:${pad(stamp.minute)}';
    final newBytes = record.newlyReceivedBytes;
    final average = record.effectiveBytesPerSecond;
    return Card(
      child: Padding(
        padding: const EdgeInsets.all(12),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                Icon(
                  Icons.check_circle_outline,
                  color: Theme.of(context).colorScheme.primary,
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    entry.sessionTitle ?? '已校验文件',
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: Theme.of(context).textTheme.titleSmall,
                  ),
                ),
              ],
            ),
            const SizedBox(height: 6),
            Text('$date · SHA-256 校验通过'),
            Text('文件大小：${historyBytes(record.verifiedBytes)}'),
            Text(
              '本轮新增有效数据：${newBytes == null ? '未记录' : historyBytes(newBytes)}',
            ),
            if (record.resumedBytes != null && record.resumedBytes! > 0)
              Text('已复用续传数据：${historyBytes(record.resumedBytes!)}'),
            Text('成功链路耗时：${historyElapsed(record.elapsedMs)}'),
            Text('有效平均速率：${average == null ? '未记录' : historyRate(average)}'),
            Text('实际链路：${record.path.label}'),
            if (record.route != HistoryRoute.archive)
              Text(
                '连接候选：${record.route.label}',
                style: Theme.of(context).textTheme.bodySmall,
              ),
            const SizedBox(height: 4),
            Text(
              '速率使用本轮新增有效数据计算（含连接及校验耗时，不含其他失败链路及重试流量）。',
              style: Theme.of(context).textTheme.bodySmall,
            ),
          ],
        ),
      ),
    );
  }
}
