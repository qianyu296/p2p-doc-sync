import 'package:flutter/material.dart';

import 'download_job.dart';
import 'models.dart';
import 'transfer_history_widgets.dart';

/// The label changes immediately after an accepted request, but does not
/// claim cleanup until the worker returns the typed terminal result.
class TransferCancelControl extends StatelessWidget {
  final DownloadJob job;
  const TransferCancelControl({super.key, required this.job});
  @override
  Widget build(BuildContext context) {
    if (job.cancelRequested) return const Text('正在取消，等待传输停止并清理临时数据…');
    if (!job.canCancel) return const Text('当前阶段或本地核心不支持安全取消。');
    return Align(
      alignment: Alignment.centerRight,
      child: OutlinedButton.icon(
        key: const ValueKey('cancel-transfer'),
        onPressed: () => job.requestCancel(),
        icon: const Icon(Icons.stop_circle_outlined),
        label: const Text('取消传输'),
      ),
    );
  }
}

/// Actual active transfer card used by Home's transfer tab.
class ActiveTransferCard extends StatelessWidget {
  final String title, route;
  final DownloadProgress? progress;
  final DownloadJob job;
  const ActiveTransferCard({
    super.key,
    required this.title,
    required this.route,
    required this.progress,
    required this.job,
  });
  String _phase(DownloadPhase phase) => switch (phase) {
    DownloadPhase.receiving => '已写入暂存',
    DownloadPhase.verifying => '最终完整性校验中',
    DownloadPhase.published => '已校验并发布',
  };
  @override
  Widget build(BuildContext context) {
    final p = progress;
    return Padding(
      padding: const EdgeInsets.only(bottom: 10),
      child: Card(
        child: Padding(
          padding: const EdgeInsets.all(15),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Row(
                children: [
                  Icon(
                    Icons.insert_drive_file_outlined,
                    color: Theme.of(context).colorScheme.primary,
                  ),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Text(
                      title,
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(fontWeight: FontWeight.w600),
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 5),
              Text(route, style: Theme.of(context).textTheme.bodySmall),
              const SizedBox(height: 12),
              LinearProgressIndicator(
                value:
                    p == null || p.totalBytes == 0
                        ? null
                        : (p.writtenBytes / p.totalBytes).clamp(0.0, 1.0),
                minHeight: 6,
                borderRadius: BorderRadius.circular(4),
              ),
              const SizedBox(height: 8),
              if (p != null)
                Text(
                  '${_phase(p.phase)} · ${historyBytes(p.writtenBytes)} / ${historyBytes(p.totalBytes)}'
                  '${p.resumedBytes > 0 ? " · 续传 ${historyBytes(p.resumedBytes)}" : ""}',
                  style: Theme.of(context).textTheme.bodySmall,
                )
              else
                const Text('正在建立可信连接'),
              TransferCancelControl(job: job),
            ],
          ),
        ),
      ),
    );
  }
}
