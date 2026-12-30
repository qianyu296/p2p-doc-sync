import 'package:flutter/material.dart';
import 'package:mobile_scanner/mobile_scanner.dart';

class QrScanPage extends StatefulWidget {
  const QrScanPage({super.key});

  @override
  State<QrScanPage> createState() => _QrScanPageState();
}

class _QrScanPageState extends State<QrScanPage> {
  bool _handled = false;
  bool _pasteOpen = false;

  Future<void> _showPasteDialog() async {
    if (_handled || _pasteOpen) return;
    _pasteOpen = true;
    try {
      final result = await showDialog<String>(
        context: context,
        builder: (_) => const _PairPasteDialog(),
      );
      if (result != null && result.isNotEmpty && mounted && !_handled) {
        _handled = true;
        Navigator.pop(context, result);
      }
    } finally {
      _pasteOpen = false;
    }
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(
        title: const Text('扫描电脑局域网二维码'),
        actions: [
          IconButton(
            tooltip: '粘贴配对信息',
            icon: const Icon(Icons.paste),
            onPressed: _showPasteDialog,
          ),
        ],
      ),
      body: Stack(
        children: [
          MobileScanner(
            onDetect: (capture) {
              if (_handled || _pasteOpen) return;
              for (final barcode in capture.barcodes) {
                final raw = barcode.rawValue;
                if (raw != null && raw.isNotEmpty) {
                  _handled = true;
                  Navigator.pop(context, raw);
                  break;
                }
              }
            },
          ),
          Align(
            alignment: Alignment.bottomCenter,
            child: Container(
              width: double.infinity,
              color: Colors.black54,
              padding: const EdgeInsets.all(16),
              child: const Text(
                '将电脑端生成的局域网二维码置于取景框内（模拟器可点右上角粘贴 JSON）',
                textAlign: TextAlign.center,
                style: TextStyle(color: Colors.white),
              ),
            ),
          ),
        ],
      ),
    );
  }
}

class _PairPasteDialog extends StatefulWidget {
  const _PairPasteDialog();
  @override
  State<_PairPasteDialog> createState() => _PairPasteDialogState();
}

class _PairPasteDialogState extends State<_PairPasteDialog> {
  final _controller = TextEditingController();
  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: const Text('手动粘贴配对 JSON'),
    content: TextField(
      controller: _controller,
      maxLines: 6,
      decoration: const InputDecoration(
        hintText: '{"version":2,"device_name":"...","iroh_node_id":"...","lan_addrs":["192.168.1.6:..."],"token":"..."}',
        border: OutlineInputBorder(),
      ),
    ),
    actions: [
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: const Text('取消'),
      ),
      FilledButton(
        onPressed: () => Navigator.pop(context, _controller.text.trim()),
        child: const Text('确定'),
      ),
    ],
  );
}
