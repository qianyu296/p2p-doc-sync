import 'dart:async';

import 'package:flutter/material.dart';
import 'package:mobile_scanner/mobile_scanner.dart';

/// The scanner plugin hides its actual error category in release builds. Keep
/// the user-facing details bounded to known camera errors (no QR contents,
/// stack traces or platform-provided strings).
enum _CameraFailure {
  permission,
  unavailable,
  initialization,
  timeout,
  recognition;

  static _CameraFailure fromError(Object error) {
    if (error is MobileScannerException) {
      switch (error.errorCode) {
        case MobileScannerErrorCode.permissionDenied:
          return permission;
        case MobileScannerErrorCode.unsupported:
          return unavailable;
        default:
          return initialization;
      }
    }
    return initialization;
  }

  String get title => switch (this) {
    permission => '没有相机权限',
    unavailable => '相机不可用',
    initialization => '无法启动相机',
    timeout => '相机启动时间过长',
    recognition => '相机识别中断',
  };

  String get guidance => switch (this) {
    permission => '请在手机设置 → 应用权限中允许本应用使用相机，然后返回点重试。也可以粘贴电脑端配对信息。',
    unavailable => '当前摄像头可能不可用。请关闭占用相机的应用，或尝试切换摄像头。',
    initialization => '请确认相机权限已开启，并关闭其他使用相机的应用，然后重试或切换摄像头。',
    timeout => '如果手机正在询问相机权限，请先完成授权。仍无响应时，可以重启本应用或先手动粘贴配对信息。',
    recognition => '请重试相机，或改用电脑端配对信息手动粘贴。',
  };
}

class QrScanPage extends StatefulWidget {
  final bool archiveConfiguration;
  const QrScanPage({super.key, this.archiveConfiguration = false});

  @override
  State<QrScanPage> createState() => _QrScanPageState();
}

class _QrScanPageState extends State<QrScanPage> with WidgetsBindingObserver {
  // Serialize this page's permission/start/stop/retry operations. Scanner
  // 7.5.1 separately serializes native sessions across multiple routes, so
  // one closing route cannot tear down another route's active camera.
  Future<void> _cameraQueue = Future<void>.value();

  MobileScannerController? _controller;
  StreamSubscription<BarcodeCapture>? _subscription;
  CameraFacing _facing = CameraFacing.back;
  _CameraFailure? _failure;
  Timer? _startupTimer;
  bool _foreground = true;
  bool _handled = false;
  bool _pasteOpen = false;
  bool _closing = false;
  bool _loading = true;
  bool _running = false;
  bool _starting = false;
  bool _scheduled = false;

  bool get _wantCamera =>
      mounted && !_closing && !_handled && !_pasteOpen && _foreground;

  MobileScannerController _newController() => MobileScannerController(
    autoStart: false,
    facing: _facing,
    formats: const [BarcodeFormat.qrCode],
  );

  @override
  void initState() {
    super.initState();
    _controller = _newController();
    final lifecycle = WidgetsBinding.instance.lifecycleState;
    _foreground = lifecycle == null || lifecycle == AppLifecycleState.resumed;
    WidgetsBinding.instance.addObserver(this);
    // Start after the route has built rather than inside MobileScanner's
    // automatic startup; permission dialogs may cause lifecycle changes.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && !_closing) _scheduleCamera();
    });
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    final foreground = state == AppLifecycleState.resumed;
    if (_foreground == foreground) return;
    _foreground = foreground;
    // Reconcile on the serial queue. In particular, never call stop while
    // start is awaiting the OS permission dialog.
    if (mounted && !_closing) {
      if (!_foreground && !_starting) setState(() => _running = false);
      _scheduleCamera();
    }
  }

  void _scheduleCamera() {
    if (_scheduled) return;
    _scheduled = true;
    _cameraQueue = _cameraQueue.then((_) async {
      _scheduled = false;
      try {
        await _reconcileCamera();
      } catch (error) {
        if (mounted && !_closing) {
          _setFailure(_CameraFailure.fromError(error));
        }
        await _releaseCamera();
      }
    });
  }

  Future<void> _reconcileCamera() async {
    if (!_wantCamera || _failure != null) {
      if (_closing || _handled || _failure != null) {
        await _releaseCamera();
      } else {
        await _stopCamera();
      }
      return;
    }

    if (_controller?.value.isRunning ?? false) {
      if (mounted && _wantCamera) {
        setState(() {
          _running = true;
          _loading = false;
        });
      }
      return;
    }

    final controller = _controller ?? _newController();
    if (_controller == null) {
      // 7.x requires a mounted preview before start. Set it up before
      // starting the controller; the plugin itself waits for attachment.
      setState(() => _controller = controller);
    }
    _subscription ??= controller.barcodes.listen(
      _onDetect,
      onError: (Object error, StackTrace stack) {
        // A bad frame is not a failed camera (MLKit may recover on the next
        // image). A scanner/platform failure is actionable.
        if (error is MobileScannerBarcodeException) return;
        if (_wantCamera && _running) {
          _setFailure(_CameraFailure.recognition);
          _scheduleCamera();
        }
      },
    );
    _starting = true;
    if (mounted && !_closing) {
      setState(() {
        _loading = true;
        _running = false;
      });
    }

    // A native camera request cannot actually be cancelled in this plugin.
    // Show a usable timeout state while it finishes, but do not launch a
    // second request or dispose it concurrently with the permission prompt.
    _startupTimer = Timer(const Duration(seconds: 20), () {
      if (mounted && !_closing && !_handled && _starting) {
        _setFailure(_CameraFailure.timeout);
      }
    });
    try {
      await controller.start(cameraDirection: _facing);
      final error = controller.value.error;
      if (error != null) {
        if (mounted && !_closing) _setFailure(_CameraFailure.fromError(error));
      } else if (!controller.value.isRunning) {
        if (mounted && !_closing) _setFailure(_CameraFailure.initialization);
      } else if (_wantCamera) {
        setState(() {
          // A late successful start supersedes the timeout message.
          _failure = null;
          _loading = false;
          _running = true;
        });
      }
    } finally {
      _startupTimer?.cancel();
      _startupTimer = null;
      _starting = false;
    }

    if (_closing || _handled || _failure != null) {
      await _releaseCamera();
    } else if (!_wantCamera) {
      await _stopCamera();
    }
    if (mounted && !_closing) {
      // Keep retry availability in sync with completion of native startup.
      setState(() => _loading = false);
    }
  }

  void _setFailure(_CameraFailure failure) {
    if (!mounted || _closing) return;
    setState(() {
      _failure = failure;
      _running = false;
      _loading = false;
    });
  }

  Future<void> _stopCamera() async {
    final controller = _controller;
    if (mounted && !_closing && _running) setState(() => _running = false);
    if (controller?.value.isRunning ?? false) await controller!.stop();
    if (mounted && !_closing && _loading) setState(() => _loading = false);
  }

  Future<void> _releaseCamera() async {
    final subscription = _subscription;
    final controller = _controller;
    _subscription = null;
    if (mounted && !_closing) {
      // Navigator.pop leaves the route mounted during its exit animation.
      // Detach the preview before disposing its controller.
      setState(() {
        _controller = null;
        _running = false;
      });
    } else {
      _controller = null;
    }
    // Cancellation immediately prevents later events; completion of a
    // stream's asynchronous cancellation must not delay native release.
    unawaited(subscription?.cancel().catchError((Object _) {}));
    if (controller == null) return;
    try {
      if (controller.value.isRunning) await controller.stop();
    } catch (_) {
      // Always dispose even if native stop reports that the camera is gone.
    }
    // Stop releases the native camera immediately. On a visible route,
    // allow the pending widget removal to build before disposing the
    // notifier; the preview otherwise can read a disposed controller
    // during a route transition.
    if (mounted && !_closing && _foreground) {
      await WidgetsBinding.instance.endOfFrame;
    }
    try {
      await controller.dispose();
    } catch (_) {
      // Do not forward native exception text; the scanner can be retried.
    }
  }

  void _retry({bool switchCamera = false}) {
    if (_starting || !_wantCamera) return;
    setState(() {
      if (switchCamera) {
        _facing =
            _facing == CameraFacing.back
                ? CameraFacing.front
                : CameraFacing.back;
      }
      _failure = null;
      _loading = true;
    });
    _scheduleCamera();
  }

  void _onDetect(BarcodeCapture capture) {
    if (!_running || !_wantCamera) return;
    for (final barcode in capture.barcodes) {
      final raw = barcode.rawValue;
      if (raw != null && raw.isNotEmpty) {
        _finish(raw);
        return;
      }
    }
  }

  void _finish(String result) {
    if (_handled || _closing || !mounted) return;
    _handled = true;
    _scheduleCamera();
    // Retain the previous raw-result contract: the existing trusted-device
    // parser and confirmation logic validate the invite in main.dart.
    Navigator.pop(context, result);
  }

  Future<void> _showPasteDialog() async {
    if (_handled || _pasteOpen || _closing) return;
    setState(() {
      _pasteOpen = true;
      _running = false;
    });
    _scheduleCamera();
    try {
      final result = await showDialog<String>(
        context: context,
        builder: (_) => _PairPasteDialog(archiveConfiguration: widget.archiveConfiguration),
      );
      if (result != null && result.isNotEmpty && mounted && !_handled) {
        _finish(result);
      }
    } finally {
      if (mounted && !_closing && !_handled) {
        setState(() => _pasteOpen = false);
        _scheduleCamera();
      }
    }
  }

  Widget _cameraMessage([_CameraFailure? override]) {
    final failure = override ?? _failure;
    if (failure == null) {
      return ColoredBox(
        color: Colors.black,
        child: Center(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (_loading)
                const CircularProgressIndicator(color: Colors.white),
              const SizedBox(height: 16),
              Text(
                _loading ? '正在启动相机…' : '相机暂未启动',
                style: const TextStyle(color: Colors.white),
              ),
              const SizedBox(height: 8),
              TextButton(
                onPressed: _showPasteDialog,
                child: Text(widget.archiveConfiguration ? '手动粘贴存档配置' : '手动粘贴配对信息'),
              ),
            ],
          ),
        ),
      );
    }
    return ColoredBox(
      color: Colors.black,
      child: SafeArea(
        child: Center(
          child: SingleChildScrollView(
            padding: const EdgeInsets.fromLTRB(24, 24, 24, 100),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                const Icon(Icons.error_outline, color: Colors.white, size: 42),
                const SizedBox(height: 12),
                Text(
                  failure.title,
                  style: const TextStyle(color: Colors.white, fontSize: 20),
                  textAlign: TextAlign.center,
                ),
                const SizedBox(height: 8),
                Text(
                  failure.guidance,
                  style: const TextStyle(color: Colors.white70),
                  textAlign: TextAlign.center,
                ),
                const SizedBox(height: 24),
                FilledButton.icon(
                  key: const ValueKey('scanner-retry'),
                  onPressed: _starting ? null : _retry,
                  icon: const Icon(Icons.refresh),
                  label: const Text('重试相机'),
                ),
                if (failure != _CameraFailure.permission)
                  OutlinedButton.icon(
                    key: const ValueKey('scanner-switch-camera'),
                    onPressed:
                        _starting ? null : () => _retry(switchCamera: true),
                    icon: const Icon(Icons.cameraswitch),
                    label: Text(
                      _facing == CameraFacing.back ? '尝试前置摄像头' : '尝试后置摄像头',
                    ),
                  ),
                TextButton(
                  key: const ValueKey('scanner-paste-fallback'),
                  onPressed: _showPasteDialog,
                  child: Text(widget.archiveConfiguration ? '手动粘贴存档配置' : '手动粘贴配对信息'),
                ),
                Text(
                  '相机错误：${failure.name}',
                  style: const TextStyle(color: Colors.white54, fontSize: 12),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final controller = _controller;
    return Scaffold(
      appBar: AppBar(
        title: Text(widget.archiveConfiguration ? '扫描存档独立凭据二维码' : '扫描电脑局域网二维码'),
        actions: [
          IconButton(
            tooltip: widget.archiveConfiguration ? '粘贴存档配置' : '粘贴配对信息',
            icon: const Icon(Icons.paste),
            onPressed: _showPasteDialog,
          ),
        ],
      ),
      body: Stack(
        fit: StackFit.expand,
        children: [
          if (controller != null)
            MobileScanner(
              key: ValueKey(controller),
              controller: controller,
              // The page owns its single barcode subscription and lifecycle.
              useAppLifecycleState: false,
              errorBuilder:
                  (context, error) =>
                      _cameraMessage(_CameraFailure.fromError(error)),
            ),
          if (!_running) _cameraMessage(),
          Align(
            alignment: Alignment.bottomCenter,
            child: SafeArea(
              top: false,
              child: Container(
                width: double.infinity,
                color: Colors.black54,
                padding: const EdgeInsets.all(16),
                child: Text(
                  widget.archiveConfiguration ? '扫描电脑端生成的存档独立凭据二维码。有效期约两分钟。不要使用管理员 Token。' :
                    '将电脑端生成的局域网二维码置于取景框内。相机不可用时，可点右上角粘贴配对 JSON。',
                  textAlign: TextAlign.center,
                  style: const TextStyle(color: Colors.white),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }

  @override
  void dispose() {
    _closing = true;
    WidgetsBinding.instance.removeObserver(this);
    _startupTimer?.cancel();
    _scheduleCamera();
    super.dispose();
  }
}

class _PairPasteDialog extends StatefulWidget {
  final bool archiveConfiguration;
  const _PairPasteDialog({required this.archiveConfiguration});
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
    title: Text(widget.archiveConfiguration ? '手动粘贴存档配置 JSON' : '手动粘贴配对 JSON'),
    content: TextField(
      controller: _controller,
      maxLines: 6,
      decoration: InputDecoration(
        hintText: widget.archiveConfiguration ?
            '{"schema":"p2p-doc-sync/archive-config/v1","server_url":"https://...","device_token":"...","expires_at":0}' :
            '{"version":2,"device_name":"...","iroh_node_id":"...","lan_addrs":["192.168.1.6:..."],"token":"..."}',
        border: const OutlineInputBorder(),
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
